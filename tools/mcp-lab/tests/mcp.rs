//! mcp-lab end to end, with raw JSON-RPC (no MCP client library): stdio and
//! streamable HTTP. Uses a copy of the committed frontmatter fixture vault.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_mcp-lab");

fn vault_copy(name: &str) -> PathBuf {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/frontmatter-vault");
    let dst = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&dst);
    let ok = Command::new("cp")
        .arg("-r")
        .arg(&src)
        .arg(&dst)
        .status()
        .unwrap()
        .success();
    assert!(ok);
    dst
}

struct Stdio_ {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Stdio_ {
    fn start(vault: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("stdio")
            .arg(vault)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Stdio_ { child, out, id: 0 };
        let init = s.request(
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert_eq!(init["protocolVersion"], "2025-11-25");
        s.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}));
        s
    }
    fn send(&mut self, v: Value) {
        let stdin = self.child.stdin.as_mut().unwrap();
        writeln!(stdin, "{v}").unwrap();
        stdin.flush().unwrap();
    }
    fn request(&mut self, method: &str, params: Value) -> Value {
        self.id += 1;
        self.send(json!({"jsonrpc": "2.0", "id": self.id, "method": method, "params": params}));
        loop {
            let mut line = String::new();
            assert!(
                self.out.read_line(&mut line).unwrap() > 0,
                "server closed stdout"
            );
            let v: Value = serde_json::from_str(&line).unwrap();
            if v["id"] == self.id {
                return v["result"].clone();
            }
        }
    }
    /// Call a tool; returns (is_error, structured content or error text).
    fn call(&mut self, name: &str, args: Value) -> (bool, Value) {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}));
        let err = r["isError"] == true;
        let body = if err {
            r["content"][0]["text"].clone()
        } else {
            r["structuredContent"].clone()
        };
        (err, body)
    }
}

impl Drop for Stdio_ {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn stdio_tools_and_verified_write() {
    let vault = vault_copy("stdio-vault");
    let mut s = Stdio_::start(&vault);

    let tools = s.request("tools/list", json!({}));
    let mut names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(names, ["query", "read_note", "set_property", "vault_info"]);
    for t in tools["tools"].as_array().unwrap() {
        assert!(
            t["outputSchema"].is_object(),
            "{} has no output schema",
            t["name"]
        );
        assert!(
            !t.to_string().contains("\"uint"),
            "non-standard integer format in {}",
            t["name"]
        );
    }

    let (err, info) = s.call("vault_info", json!({}));
    assert!(!err, "{info}");
    assert_eq!(info["notes"], 14);
    assert!(
        info["properties"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p["key"] == "quantity")
    );

    // Columns are named after what was written.
    let (err, q) = s.call(
        "query",
        json!({"sql": "SELECT path, name, quantity FROM documents WHERE type = 'inventory-item'"}),
    );
    assert!(!err, "{q}");
    assert_eq!(q["columns"], json!(["path", "name", "quantity"]));
    assert_eq!(
        q["rows"],
        json!([["Inventory/USB-C to HDMI.md", "USB-C to HDMI adapter", "2"]])
    );

    let (err, msg) = s.call("query", json!({"sql": "DELETE FROM documents"}));
    assert!(
        err && msg.as_str().unwrap().contains("only SELECT"),
        "{msg}"
    );

    let path = "Inventory/USB-C to HDMI.md";
    let before = std::fs::read_to_string(vault.join(path)).unwrap();
    let (_, note) = s.call("read_note", json!({"path": path}));
    let rev = note["revision"].as_str().unwrap().to_string();

    // A JSON number is written as a YAML number; only that line changes.
    let (err, w) = s.call(
        "set_property",
        json!({"path": path, "key": "quantity", "value": 3, "expected_revision": rev}),
    );
    assert!(!err, "{w}");
    let after = std::fs::read_to_string(vault.join(path)).unwrap();
    assert_eq!(after, before.replace("quantity: 2\n", "quantity: 3\n"));
    let (_, q) = s.call(
        "query",
        json!({"sql": format!("SELECT quantity FROM documents WHERE path = '{path}'")}),
    );
    assert_eq!(q["rows"], json!([["3"]]), "read-your-writes");

    // Stale revision: conflict, nothing written.
    let (err, msg) = s.call(
        "set_property",
        json!({"path": path, "key": "quantity", "value": 9, "expected_revision": rev}),
    );
    assert!(
        err && msg.as_str().unwrap().starts_with("conflict"),
        "{msg}"
    );
    assert_eq!(std::fs::read_to_string(vault.join(path)).unwrap(), after);

    // Refused edit (anchored value) and paths outside the vault.
    let (_, n) = s.call("read_note", json!({"path": "Notes/Anchors.md"}));
    let (err, msg) = s.call("set_property", json!({"path": "Notes/Anchors.md", "key": "base", "value": "x", "expected_revision": n["revision"]}));
    assert!(err && msg.as_str().unwrap().contains("anchored"), "{msg}");
    for bad in ["../../Cargo.toml", "/etc/passwd", ""] {
        let (err, _) = s.call("read_note", json!({"path": bad}));
        assert!(err, "{bad:?} should be refused");
    }
}

fn http(
    port: u16,
    method: &str,
    path: &str,
    host: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    c.write_all(req.as_bytes()).unwrap();
    let mut resp = String::new();
    c.read_to_string(&mut resp).unwrap();
    let status = resp.split(' ').nth(1).unwrap().parse().unwrap();
    (status, resp)
}

#[test]
fn http_mcp_and_plain_api_share_one_engine() {
    let vault = vault_copy("http-vault");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut child = Command::new(BIN)
        .args(["http", vault.to_str().unwrap(), "--port", &port.to_string()])
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let host = format!("127.0.0.1:{port}");
    let ready = (0..100).any(|_| {
        std::thread::sleep(std::time::Duration::from_millis(50));
        TcpStream::connect(("127.0.0.1", port)).is_ok()
    });
    assert!(ready, "server did not start");

    let json_ct = [
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
    ];
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
    let (status, resp) = http(port, "POST", "/mcp", &host, &json_ct, init);
    assert_eq!(status, 200, "{resp}");
    assert!(
        resp.contains("\"serverInfo\":{\"name\":\"vaultdb-mcp-lab\""),
        "{resp}"
    );

    let (status, _) = http(port, "POST", "/mcp", "evil.example", &json_ct, init);
    assert_eq!(
        status, 403,
        "foreign Host header must be refused (DNS rebinding)"
    );

    let (status, resp) = http(
        port,
        "POST",
        "/api/query",
        &host,
        &json_ct[..1],
        r#"{"sql":"SELECT name FROM documents WHERE name IS NOT NULL ORDER BY name"}"#,
    );
    assert_eq!(status, 200, "{resp}");
    assert!(
        resp.contains(r#"{"columns":["name"],"rows":[["Resistor kit"],["USB-C to HDMI adapter"]]"#),
        "{resp}"
    );

    // The plain API is protected like /mcp: foreign Host, or foreign Origin.
    let q = r#"{"sql":"SELECT path FROM documents"}"#;
    let (status, _) = http(port, "POST", "/api/query", "evil.example", &json_ct[..1], q);
    assert_eq!(status, 403, "foreign Host on /api");
    let (status, _) = http(port, "GET", "/api/info", "evil.example:80", &[], "");
    assert_eq!(status, 403, "foreign Host on /api/info");
    let with_origin = [json_ct[0], ("Origin", "http://evil.example")];
    let (status, _) = http(port, "POST", "/api/query", &host, &with_origin, q);
    assert_eq!(status, 403, "foreign Origin on /api");
    let local_origin = [json_ct[0], ("Origin", "http://localhost:3000")];
    let (status, _) = http(
        port,
        "POST",
        "/api/query",
        &format!("localhost:{port}"),
        &local_origin,
        q,
    );
    assert_eq!(status, 200, "loopback Host and Origin are fine");

    let _ = child.kill();
    let _ = child.wait();
}
