//! `vaultdb serve` end to end with raw JSON-RPC and raw HTTP (no client
//! library): MCP over stdio, MCP and the JSON API over HTTP, and the watcher.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const BIN: &str = env!("CARGO_BIN_EXE_vaultdb");

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn vault_copy(name: &str) -> PathBuf {
    let dst = std::env::temp_dir().join(format!("vaultdb-serve-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dst);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault"),
        &dst,
    );
    dst
}

struct Mcp {
    child: Child,
    out: BufReader<std::process::ChildStdout>,
    id: u64,
}

impl Mcp {
    fn start(vault: &Path) -> Self {
        let mut child = Command::new(BIN)
            .arg("-C")
            .arg(vault)
            .args(["serve", "--stdio"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let out = BufReader::new(child.stdout.take().unwrap());
        let mut s = Mcp { child, out, id: 0 };
        let init = s.request(
            "initialize",
            json!({"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "test", "version": "0"}}),
        );
        assert_eq!(init["serverInfo"]["name"], "vaultdb");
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
    /// (is_error, structured content or error text)
    fn call(&mut self, name: &str, args: Value) -> (bool, Value) {
        let r = self.request("tools/call", json!({"name": name, "arguments": args}));
        let err = r["isError"] == true;
        (
            err,
            if err {
                r["content"][0]["text"].clone()
            } else {
                r["structuredContent"].clone()
            },
        )
    }
}

impl Drop for Mcp {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

#[test]
fn mcp_over_stdio() {
    let vault = vault_copy("stdio");
    let mut s = Mcp::start(&vault);

    let tools = s.request("tools/list", json!({}));
    let mut names: Vec<&str> = tools["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| t["name"].as_str().unwrap())
        .collect();
    names.sort();
    assert_eq!(
        names,
        [
            "attach_file",
            "batch",
            "changes",
            "create_note",
            "delete_note",
            "edit_body",
            "grep",
            "move_note",
            "query",
            "read_file",
            "read_note",
            "read_notes",
            "replace_file",
            "replace_note",
            "search",
            "sign_url",
            "update_properties",
            "vault_info"
        ]
    );
    // Links need the HTTP server: over stdio, sign_url says so.
    let (err, msg) = s.call("sign_url", json!({"path": "Home.md"}));
    assert!(
        err && msg.as_str().unwrap().contains("HTTP server"),
        "{msg}"
    );
    for t in tools["tools"].as_array().unwrap() {
        // read_file returns the image itself (MCP image content), not JSON.
        assert!(
            t["name"] == "read_file" || t["outputSchema"].is_object(),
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
    assert_eq!(info["notes"], 9);
    assert_eq!(info["properties"][0]["key"], "type");
    assert_eq!(info["conflict_copies"], 1);

    let (err, q) = s.call("query", json!({"sql": "SELECT path FROM links WHERE resolved = 'Projects/Alpha.md' AND path <> resolved ORDER BY path"}));
    assert!(!err, "{q}");
    assert_eq!(
        q["rows"],
        json!([["Home.md"], ["People/Ana.md"], ["Projects/Beta.md"]])
    );
    let (err, msg) = s.call("query", json!({"sql": "DELETE FROM documents"}));
    assert!(
        err && msg.as_str().unwrap().contains("only SELECT"),
        "{msg}"
    );

    let (err, r) = s.call(
        "search",
        json!({"query": "budget review", "where": "type = 'project'"}),
    );
    assert!(!err, "{r}");
    assert_eq!(r["hits"][0]["path"], "Projects/Alpha.md");
    assert_eq!(r["hits"][0]["heading"], "Risks");
    assert_eq!(r["hits"][0]["matched"], json!(["text"]));
    // Nothing matches every group: partial, explained; or ask for any word.
    let (err, r) = s.call("search", json!({"query": "budget zzzqqq"}));
    assert!(!err, "{r}");
    assert_eq!(
        (&r["partial"], &r["hits"][0]["missing"]),
        (&json!(true), &json!(["zzzqqq"]))
    );
    assert_eq!(
        r["groups"],
        json!([{"group": "budget", "notes": 1}, {"group": "zzzqqq", "notes": 0}])
    );
    assert!(
        r["explanation"].as_str().unwrap().contains("match \"any\""),
        "{r}"
    );
    let (err, r) = s.call("search", json!({"query": "budget zzzqqq", "match": "any"}));
    assert!(
        !err && r["partial"] == json!(false) && r.get("explanation").is_none(),
        "{r}"
    );
    assert_eq!(r["hits"][0]["path"], "Projects/Alpha.md");

    // grep: an exact substring full of regex characters, search-shaped hits.
    let (err, r) = s.call("grep", json!({"pattern": "[ ] budget", "context": 0}));
    assert!(!err, "{r}");
    assert_eq!(
        r["hits"],
        json!([{"path": "Projects/Alpha.md", "heading": "Risks", "line": 13, "line_start": 13,
                "line_end": 13, "snippet": "- [[ ] budget] review #finance"}])
    );
    assert!(
        r.get("hint").is_none(),
        "punctuation is what grep is for: {r}"
    );
    let (err, r) = s.call("grep", json!({"pattern": "budget review"}));
    assert!(!err, "{r}");
    assert!(
        r["hint"].as_str().unwrap().contains("Use search for words"),
        "{r}"
    );
    let (_, r) = s.call("grep", json!({"pattern": "budget.*review", "regex": true}));
    assert!(r.get("hint").is_none(), "{r}");
    let (err, msg) = s.call("grep", json!({"pattern": "(", "regex": true}));
    assert!(
        err && msg.as_str().unwrap().contains("invalid regular expression"),
        "{msg}"
    );

    // Several notes at once: in order, duplicates once, failures listed apart.
    let (err, r) = s.call(
        "read_notes",
        json!({"paths": ["Projects/Beta.md", "Nope.md", "Projects/Alpha.md", "../x.md", "Projects/Beta.md"],
               "part": "body"}),
    );
    assert!(!err, "{r}");
    let got: Vec<&str> = r["notes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["path"].as_str().unwrap())
        .collect();
    assert_eq!(got, ["Projects/Beta.md", "Projects/Alpha.md"]);
    assert!(
        r["notes"][1]["body"]
            .as_str()
            .unwrap()
            .starts_with("# Alpha")
    );
    assert!(
        r["notes"][0]["revision"]
            .as_str()
            .unwrap()
            .starts_with("blake3:")
    );
    let errors: Vec<(&str, &str)> = r["errors"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| (e["path"].as_str().unwrap(), e["kind"].as_str().unwrap()))
        .collect();
    assert_eq!(
        errors,
        [("Nope.md", "not_found"), ("../x.md", "bad_request")]
    );
    let many: Vec<String> = (0..21).map(|i| format!("n{i}.md")).collect();
    let (err, msg) = s.call("read_notes", json!({"paths": many}));
    assert!(err && msg.as_str().unwrap().contains("at most 20"), "{msg}");

    // The body alone: everything after the frontmatter, even past a `---`
    // divider in the text (stripping it by hand is where clients go wrong).
    let divided = "---\ntype: howto\n---\n# Steps\n\nFirst.\n\n---\n\nThen cvt.\n";
    std::fs::write(vault.join("Divided.md"), divided).unwrap();
    let (err, r) = s.call("read_note", json!({"path": "Divided.md", "part": "body"}));
    assert!(!err, "{r}");
    assert_eq!(r["body"], "# Steps\n\nFirst.\n\n---\n\nThen cvt.\n");
    assert_eq!((r["body_line"].as_i64(), r.get("content")), (Some(4), None));
    assert_eq!(r["properties"]["type"], "howto");
    let (_, r) = s.call("read_note", json!({"path": "Divided.md"}));
    assert_eq!(
        (r["content"].as_str(), r.get("body")),
        (Some(divided), None)
    );

    // Verified property update: typed values, only those lines change.
    let path = "Projects/Alpha.md";
    let before = std::fs::read_to_string(vault.join(path)).unwrap();
    let (_, note) = s.call("read_note", json!({"path": path}));
    let rev = note["revision"].as_str().unwrap().to_string();
    let (err, w) = s.call(
        "update_properties",
        json!({"path": path, "expected_revision": rev, "set": {"budget": 1500, "status": "done"}, "remove": ["due"]}),
    );
    assert!(!err, "{w}");
    let after = std::fs::read_to_string(vault.join(path)).unwrap();
    assert_eq!(
        after,
        before
            .replace("status: active", "status: done")
            .replace("budget: 1200", "budget: 1500")
            .replace("due: 2026-03-01\n", "")
    );
    let (_, q) = s.call(
        "query",
        json!({"sql": "SELECT status FROM documents WHERE basename = 'Alpha'"}),
    );
    assert_eq!(q["rows"], json!([["done"]]), "read-your-writes");

    // Stale revision: conflict, with advice; nothing written.
    let (err, msg) = s.call(
        "update_properties",
        json!({"path": path, "expected_revision": rev, "set": {"status": "x"}}),
    );
    assert!(
        err && msg.as_str().unwrap().contains("Read the note again"),
        "{msg}"
    );
    let (err, _) = s.call(
        "replace_note",
        json!({"path": path, "expected_revision": rev, "content": "gone"}),
    );
    assert!(err);
    assert_eq!(std::fs::read_to_string(vault.join(path)).unwrap(), after);

    // Create and replace.
    let (err, w) = s.call(
        "create_note",
        json!({"path": "Inbox/New.md", "properties": {"type": "idea"}, "body": "See [[Home]].\n"}),
    );
    assert!(!err, "{w}");
    assert_eq!(
        std::fs::read_to_string(vault.join("Inbox/New.md")).unwrap(),
        "---\ntype: idea\n---\nSee [[Home]].\n"
    );
    let (err, msg) = s.call("create_note", json!({"path": "Inbox/New.md"}));
    assert!(
        err && msg.as_str().unwrap().contains("already exists"),
        "{msg}"
    );
    // Properties are written in the order given, not sorted (V3, C9).
    let (err, ordered) = s.call(
        "create_note",
        json!({"path": "Inbox/Ordered.md",
               "properties": {"type": "idea", "status": "new", "area": "home"}}),
    );
    assert!(!err, "{ordered}");
    assert_eq!(
        std::fs::read_to_string(vault.join("Inbox/Ordered.md")).unwrap(),
        "---\ntype: idea\nstatus: new\narea: home\n---\n"
    );
    let (err, w2) = s.call("replace_note", json!({"path": "Inbox/New.md", "expected_revision": w["revision"], "content": "# Replaced\n"}));
    assert!(!err, "{w2}");
    assert_eq!(w2["previous_revision"], w["revision"]);

    // Body edits: several in one call, against the note as read.
    let (err, w3) = s.call(
        "edit_body",
        json!({"path": "Inbox/New.md", "expected_revision": w2["revision"], "edits": [
            {"op": "append", "heading": "Replaced", "text": "- [ ] first"},
            {"op": "replace_text", "old": "# Replaced", "new": "# Renamed"},
            {"op": "append", "text": "\n## Notes\nend"}
        ]}),
    );
    assert!(!err, "{w3}");
    assert_eq!(
        std::fs::read_to_string(vault.join("Inbox/New.md")).unwrap(),
        "# Renamed\n- [ ] first\n\n## Notes\nend\n"
    );
    assert_eq!(
        w3["edits"],
        json!([
            {"line_start": 2, "line_end": 2},
            {"line_start": 1, "line_end": 1},
            {"line_start": 3, "line_end": 5}
        ])
    );
    assert_eq!(w3["previous_revision"], w2["revision"]);
    let (err, w4) = s.call(
        "edit_body",
        json!({"path": "Inbox/New.md", "expected_revision": w3["revision"], "edits": [{"op": "set_task", "text": "First"}]}),
    );
    assert!(!err, "{w4}");
    assert!(w4.get("hints").is_none(), "{w4}");
    let (_, q) = s.call(
        "query",
        json!({"sql": "SELECT status FROM tasks WHERE path = 'Inbox/New.md'"}),
    );
    assert_eq!(q["rows"], json!([["x"]]), "read-your-writes");
    // A refused edit says why, and nothing is written.
    let (err, msg) = s.call(
        "edit_body",
        json!({"path": "Inbox/New.md", "expected_revision": w4["revision"], "edits": [
            {"op": "set_task", "line": 2, "done": false},
            {"op": "append", "heading": "Nope", "text": "x"}
        ]}),
    );
    let msg = msg.as_str().unwrap_or_default().to_string();
    assert!(
        err && msg.contains("edit 2 (append)") && msg.contains("\"Notes\" (line 4)"),
        "{msg}"
    );
    let (err, msg) = s.call(
        "edit_body",
        json!({"path": "Inbox/New.md", "expected_revision": w4["revision"], "edits": [{"op": "set_task", "lines": 2}]}),
    );
    assert!(err, "unknown fields are refused: {msg}");
    let (_, now) = s.call("read_note", json!({"path": "Inbox/New.md"}));
    assert_eq!(now["revision"], w4["revision"]);
    // Ticking a box with replace_text works, with a hint to use set_task.
    let (err, w5) = s.call(
        "edit_body",
        json!({"path": "Inbox/New.md", "expected_revision": w4["revision"], "edits": [
            {"op": "replace_text", "old": "- [x] first", "new": "- [ ] first"}
        ]}),
    );
    assert!(!err, "{w5}");
    let hint = w5["hints"][0].as_str().unwrap_or_default();
    assert!(
        hint.contains("set_task") && hint.contains("\"first\""),
        "{w5}"
    );

    // Moves update links and report plain mentions; deletes go to the trash.
    let (err, m) = s.call(
        "move_note",
        json!({"path": "Projects/Alpha.md", "new_path": "Projects/Alpha Prime.md"}),
    );
    assert!(!err, "{m}");
    assert_eq!(m["new_path"], "Projects/Alpha Prime.md");
    assert_eq!(m["updated_notes"].as_array().unwrap().len(), 4, "{m}");
    assert!(m.get("unfixed_links").is_none(), "{m}");
    assert_eq!(m["other_mentions"][1]["text"], "# Alpha", "{m}");
    let (_, q) = s.call(
        "query",
        json!({"sql": "SELECT count(*) FROM links WHERE resolved = 'Projects/Alpha Prime.md'"}),
    );
    assert_eq!(q["rows"], json!([[5]]), "read-your-writes");
    let (err, m) = s.call(
        "move_note",
        json!({"path": "Projects/Beta.md", "new_path": "Archive/", "expected_revision": "blake3:0"}),
    );
    assert!(err && m.as_str().unwrap().contains("conflict"), "{m}");
    let (err, d) = s.call("delete_note", json!({"path": "Projects/Beta.md"}));
    assert!(!err, "{d}");
    assert_eq!(d["trash_path"], ".trash/Projects/Beta.md");
    assert_eq!(d["linked_from"], json!(["Home.md"]));

    for bad in ["../../Cargo.toml", "/etc/passwd", "", ".obsidian/app.json"] {
        let (err, _) = s.call("read_note", json!({"path": bad}));
        assert!(err, "{bad:?} should be refused");
    }
    std::fs::remove_dir_all(&vault).unwrap();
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
    let body = resp
        .split_once("\r\n\r\n")
        .map(|x| x.1.to_string())
        .unwrap_or_default();
    (status, body)
}

#[test]
fn http_api_mcp_and_watcher() {
    let vault = vault_copy("http");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    // Start a server; it is killed when the guard drops, also on a panic.
    let launch = |extra: &[&str]| {
        let child = Command::new(BIN)
            .arg("-C")
            .arg(&vault)
            .args(["serve", "--port", &port.to_string()])
            .args(extra)
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let ready = (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        });
        assert!(ready, "server did not start");
        KillOnDrop(child)
    };
    let server = launch(&[]);
    let host = format!("127.0.0.1:{port}");

    // The token file exists before the server listens, private to its owner.
    let token_file = vault.join(".vaultdb/server.token");
    let token = std::fs::read_to_string(&token_file)
        .unwrap()
        .trim()
        .to_string();
    assert_eq!(token.len(), 64);
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&token_file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let bearer = format!("Bearer {token}");
    let auth = ("Authorization", bearer.as_str());
    let ct = [("Content-Type", "application/json"), auth];

    // No token, or a wrong one: 401 on every route.
    let plain = [("Content-Type", "application/json")];
    let wrong = [
        ("Content-Type", "application/json"),
        ("Authorization", "Bearer 00"),
    ];
    for (method, path, headers) in [
        ("POST", "/api/query", &plain[..]),
        ("POST", "/api/query", &wrong[..]),
        ("POST", "/mcp", &plain[..]),
        ("GET", "/api", &plain[..]),
    ] {
        let (s, body) = http(port, method, path, &host, headers, r#"{"sql":"SELECT 1"}"#);
        assert_eq!(s, 401, "{method} {path}: {body}");
    }
    let api = |op: &str, body: Value| -> (u16, Value) {
        let (s, b) = http(
            port,
            "POST",
            &format!("/api/{op}"),
            &host,
            &ct,
            &body.to_string(),
        );
        (s, serde_json::from_str(&b).unwrap_or(Value::String(b)))
    };

    // GET /api names the version, so clients can check what they talk to.
    let (s, b) = http(port, "GET", "/api", &host, &[auth], "");
    let listing: Value = serde_json::from_str(&b).unwrap();
    assert_eq!(s, 200, "{b}");
    assert_eq!(listing["version"], json!(env!("CARGO_PKG_VERSION")));
    assert!(
        listing["operations"]
            .as_array()
            .unwrap()
            .contains(&json!("query"))
    );

    let (s, q) = api(
        "query",
        json!({"sql": "SELECT basename FROM documents WHERE type = 'project' ORDER BY 1"}),
    );
    assert_eq!((s, &q["rows"]), (200, &json!([["Alpha"], ["Beta"]])));

    // Conflict is 409, bad input 400, unknown operation 404.
    let (_, note) = api("read_note", json!({"path": "Projects/Beta.md"}));
    let (s, e) = api(
        "update_properties",
        json!({"path": "Projects/Beta.md", "expected_revision": "blake3:00", "set": {"a": 1}}),
    );
    assert_eq!((s, &e["error"]["kind"]), (409, &json!("conflict")));
    let (s, _) = api(
        "update_properties",
        json!({"path": "Projects/Beta.md", "expected_revision": note["revision"], "set": {"status": "via-api"}}),
    );
    assert_eq!(s, 200);
    assert_eq!(
        api(
            "query",
            json!({"sql": "SELECT status FROM documents WHERE basename = 'Beta'"})
        )
        .1["rows"],
        json!([["via-api"]])
    );
    assert_eq!(api("query", json!({"sql": "DROP TABLE files_t"})).0, 400);
    assert_eq!(api("read_note", json!({"wrong": 1})).0, 400);
    let (s, e) = api(
        "edit_body",
        json!({"path": "Projects/Beta.md", "expected_revision": "blake3:00", "edits": [{"op": "append", "text": "x"}]}),
    );
    assert_eq!((s, &e["error"]["kind"]), (409, &json!("conflict")));
    let (_, note) = api("read_note", json!({"path": "Projects/Beta.md"}));
    let (s, e) = api(
        "edit_body",
        json!({"path": "Projects/Beta.md", "expected_revision": note["revision"], "edits": [{"op": "set_task", "line": 1}]}),
    );
    assert_eq!(
        (s, &e["error"]["kind"]),
        (400, &json!("bad_request")),
        "{e}"
    );
    assert_eq!(api("nope", json!({})).0, 404);

    // A 15 MB attachment fits through HTTP as base64; over 16 MB is refused.
    {
        use base64::Engine;
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let mut big = b"%PDF-1.4\n".to_vec();
        big.resize(15 << 20, b' ');
        let (_, home) = api("read_note", json!({"path": "Home.md"}));
        let (s, a) = api(
            "attach_file",
            json!({"path": "Files/big.pdf", "content_base64": b64(&big),
                   "embed_in": "Home.md", "note_revision": home["revision"]}),
        );
        assert_eq!(s, 200, "{a}");
        assert_eq!(
            std::fs::metadata(vault.join("Files/big.pdf"))
                .unwrap()
                .len(),
            15 << 20
        );
        assert_eq!(a["embedded"]["note"], "Home.md");
        let (s, f) = api("read_note", json!({"path": "Files/big.pdf"}));
        assert_eq!(
            (s, &f["file"]["type"]),
            (200, &json!("application/pdf")),
            "{f}"
        );
        assert_eq!(f["file"]["linked_from"], json!(["Home.md"]));
        assert_eq!(f["revision"], a["revision"]);
        assert!(f.get("content").is_none());
        big.resize(17 << 20, b' ');
        let (s, e) = api(
            "attach_file",
            json!({"path": "Files/huge.pdf", "content_base64": b64(&big)}),
        );
        assert_eq!(s, 400, "{e}");
        assert!(
            e["error"]["message"].as_str().unwrap().contains("16 MB"),
            "{e}"
        );
        let (s, e) = api(
            "attach_file",
            json!({"path": "Files/bad.png", "content_base64": "not base64!"}),
        );
        assert_eq!(s, 400, "{e}");
        let (s, r) = api(
            "replace_file",
            json!({"path": "Files/big.pdf", "content_base64": b64(b"%PDF-1.7\nnew"),
                   "expected_revision": a["revision"]}),
        );
        assert_eq!(s, 200, "{r}");
        assert_eq!(r["previous_version"], ".trash/Files/big.pdf");
    }

    // An external edit shows up without anyone running `vaultdb index` (36.5).
    std::fs::write(
        vault.join("Projects/Plan.md"),
        "---\nstatus: external\n---\n",
    )
    .unwrap();
    let start = Instant::now();
    loop {
        let (_, q) = api(
            "query",
            json!({"sql": "SELECT status FROM documents WHERE path = 'Projects/Plan.md'"}),
        );
        if q["rows"] == json!([["external"]]) {
            break;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "external edit not seen: {q}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }

    // MCP on the same server and engine.
    let mcp_h = [
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
        auth,
    ];
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
    let (s, body) = http(port, "POST", "/mcp", &host, &mcp_h, init);
    assert_eq!(s, 200, "{body}");
    assert!(
        body.contains("\"serverInfo\":{\"name\":\"vaultdb\""),
        "{body}"
    );

    // Closing a session answers 204 (the Python SDK warns on 202), and the
    // session is gone afterwards.
    let (s, h, _) = http_req(port, "POST", "/mcp", &mcp_h, Some(init.as_bytes()));
    assert_eq!(s, 200);
    let sid = header(&h, "mcp-session-id").unwrap().to_string();
    let close = [auth, ("Mcp-Session-Id", sid.as_str())];
    let (s, _, body) = http_req(port, "DELETE", "/mcp", &close, None);
    assert_eq!(s, 204, "{}", String::from_utf8_lossy(&body));
    assert!(body.is_empty());
    let list = r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#;
    let gone = [mcp_h[0], mcp_h[1], auth, ("Mcp-Session-Id", sid.as_str())];
    let (s, _, _) = http_req(port, "POST", "/mcp", &gone, Some(list.as_bytes()));
    assert!(s >= 400, "a closed session still answered {s}");

    // DNS rebinding: a foreign Host or Origin is refused on every route.
    assert_eq!(
        http(port, "POST", "/mcp", "evil.example", &mcp_h, init).0,
        403
    );
    assert_eq!(
        http(port, "POST", "/api/query", "evil.example", &ct, "{}").0,
        403
    );
    assert_eq!(
        http(
            port,
            "GET",
            "/api",
            &host,
            &[("Origin", "http://evil.example"), auth],
            ""
        )
        .0,
        403
    );
    assert_eq!(
        http(
            port,
            "GET",
            "/api",
            &format!("localhost:{port}"),
            &[("Origin", "http://localhost:3000"), auth],
            ""
        )
        .0,
        200
    );

    // A restart keeps the token, so configured clients keep working;
    // --rotate-token replaces it.
    drop(server);
    let read_token = || {
        std::fs::read_to_string(&token_file)
            .unwrap()
            .trim()
            .to_string()
    };
    drop(launch(&["--no-watch"]));
    assert_eq!(read_token(), token);
    drop(launch(&["--no-watch", "--rotate-token"]));
    assert_ne!(read_token(), token);
    std::fs::remove_dir_all(&vault).unwrap();
}

struct KillOnDrop(std::process::Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// A raw HTTP request; the response's status, headers (names lowercased) and
/// body as bytes.
fn http_bytes(
    port: u16,
    path: &str,
    headers: &[(&str, &str)],
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    http_req(port, "GET", path, headers, None)
}

/// [`http_bytes`] with any method, and a body sent with its length.
fn http_req(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if let Some(b) = body {
        req.push_str(&format!("Content-Length: {}\r\n", b.len()));
    }
    req.push_str("\r\n");
    c.write_all(req.as_bytes()).unwrap();
    if let Some(b) = body {
        // The server may answer (and close) before reading it all.
        let _ = c.write_all(b);
    }
    let mut resp = Vec::new();
    c.read_to_end(&mut resp).unwrap();
    let split = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(resp[..split].to_vec()).unwrap();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    (status, headers, resp[split + 4..].to_vec())
}

fn header<'a>(h: &'a [(String, String)], name: &str) -> Option<&'a str> {
    h.iter().find(|(k, _)| k == name).map(|(_, v)| v.as_str())
}

fn photo(w: u32, h: u32) -> Vec<u8> {
    let img = image::RgbImage::from_fn(w, h, |x, y| {
        image::Rgb([(x % 256) as u8, (y % 256) as u8, 90])
    });
    let mut out = std::io::Cursor::new(Vec::new());
    image::DynamicImage::ImageRgb8(img)
        .write_to(&mut out, image::ImageFormat::Jpeg)
        .unwrap();
    out.into_inner()
}

#[test]
fn files_and_scaled_images_over_http_and_mcp() {
    let vault = vault_copy("files");
    let big = photo(1600, 1200);
    std::fs::write(vault.join("assets/my photo.jpg"), &big).unwrap();
    std::fs::write(vault.join("assets/page.html"), "<script>alert(1)</script>").unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let _server = KillOnDrop(
        Command::new(BIN)
            .arg("-C")
            .arg(&vault)
            .args(["serve", "--port", &port.to_string()])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        }),
        "server did not start"
    );
    let token = std::fs::read_to_string(vault.join(".vaultdb/server.token")).unwrap();
    let bearer = format!("Bearer {}", token.trim());
    let auth = [("Authorization", bearer.as_str())];
    let get = |path: &str| http_bytes(port, path, &auth);

    // No token: 401, as on every route.
    assert_eq!(http_bytes(port, "/files/Home.md", &[]).0, 401);

    // A note, byte for byte, with its revision as the ETag.
    let (s, h, body) = get("/files/Projects/Alpha.md");
    assert_eq!(s, 200);
    assert_eq!(
        body,
        std::fs::read(vault.join("Projects/Alpha.md")).unwrap()
    );
    assert_eq!(
        header(&h, "content-type"),
        Some("text/markdown; charset=utf-8")
    );
    let rev = header(&h, "x-vaultdb-revision").unwrap().to_string();
    assert_eq!(header(&h, "etag").unwrap(), format!("\"{rev}\""));
    assert_eq!(header(&h, "cache-control"), Some("private, no-cache"));
    assert_eq!(header(&h, "x-content-type-options"), Some("nosniff"));
    assert!(
        header(&h, "content-security-policy")
            .unwrap()
            .contains("sandbox")
    );

    // Revalidation, and reads pinned to a revision.
    let etag = format!("\"{rev}\"");
    let (s, _, body) = http_bytes(
        port,
        "/files/Projects/Alpha.md",
        &[auth[0], ("If-None-Match", &etag)],
    );
    assert_eq!((s, body.len()), (304, 0));
    let (s, h, _) = get(&format!("/files/Projects/Alpha.md?rev={rev}"));
    assert_eq!(s, 200);
    assert!(header(&h, "cache-control").unwrap().contains("immutable"));
    let (s, _, body) = get("/files/Projects/Alpha.md?rev=blake3:00");
    assert_eq!(s, 409, "{}", String::from_utf8_lossy(&body));

    // An image with a space in its name: original, then scaled.
    let (s, h, body) = get("/files/assets/my%20photo.jpg");
    assert_eq!((s, header(&h, "content-type")), (200, Some("image/jpeg")));
    assert_eq!(body, big);
    assert_eq!(header(&h, "x-vaultdb-scaled"), None);
    let (s, h, body) = get("/files/assets/my%20photo.jpg?size=300");
    assert_eq!(s, 200);
    assert_eq!(header(&h, "x-vaultdb-scaled"), Some("true"));
    let img = image::load_from_memory(&body).unwrap();
    assert_eq!((img.width(), img.height()), (512, 384));
    let photo_rev = header(&h, "x-vaultdb-revision").unwrap().to_string();
    assert_eq!(header(&h, "etag").unwrap(), format!("\"{photo_rev}@512\""));
    // An image that already fits, and a file that is not an image.
    let (s, h, _) = get("/files/assets/my%20photo.jpg?size=2048");
    assert_eq!((s, header(&h, "x-vaultdb-scaled")), (200, Some("false")));
    let (s, h, _) = get("/files/assets/diagram.svg?size=128");
    assert_eq!((s, header(&h, "x-vaultdb-scaled")), (200, Some("false")));
    assert_eq!(header(&h, "content-type"), Some("image/svg+xml"));
    assert_eq!(get("/files/assets/my%20photo.jpg?size=0").0, 400);
    assert_eq!(get("/files/assets/my%20photo.jpg?size=big").0, 400);

    // HTML is a download, never a page on the server's origin.
    let (_, h, _) = get("/files/assets/page.html");
    assert_eq!(header(&h, "content-disposition"), Some("attachment"));

    // Only files of the vault: never VaultDB's own files, hidden folders or
    // anything outside.
    for (path, want) in [
        ("/files/.vaultdb/server.token", 400),
        ("/files/.vaultdb/index.sqlite", 400),
        ("/files/.obsidian/app.json", 400),
        ("/files/%2e%2e/%2e%2e/etc/passwd", 400),
        ("/files/Projects/..%2f..%2fetc/passwd", 400),
        ("/files/Projects", 400),
        ("/files/Nope.png", 404),
    ] {
        let (s, _, body) = get(path);
        assert_eq!(s, want, "{path}: {}", String::from_utf8_lossy(&body));
    }

    // The JSON API's read_file: base64 of the scaled image.
    let (s, body) = http(
        port,
        "POST",
        "/api/read_file",
        &format!("127.0.0.1:{port}"),
        &[("Content-Type", "application/json"), auth[0]],
        r#"{"path": "assets/my photo.jpg", "size": 256}"#,
    );
    assert_eq!(s, 200, "{body}");
    let r: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(
        (r["width"].clone(), r["height"].clone(), r["scaled"].clone()),
        (json!(256), json!(192), json!(true))
    );
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(r["content_base64"].as_str().unwrap())
        .unwrap();
    assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 256);

    // MCP's read_file: the image itself, then its details.
    let mut m = Mcp::start(&vault);
    let r = m.request(
        "tools/call",
        json!({"name": "read_file", "arguments": {"path": "assets/my photo.jpg", "size": 128}}),
    );
    assert_ne!(r["isError"], true, "{r}");
    assert_eq!(r["content"][0]["type"], "image");
    assert_eq!(r["content"][0]["mimeType"], "image/jpeg");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(r["content"][0]["data"].as_str().unwrap())
        .unwrap();
    assert_eq!(image::load_from_memory(&bytes).unwrap().width(), 128);
    let details: Value = serde_json::from_str(r["content"][1]["text"].as_str().unwrap()).unwrap();
    assert_eq!(details["revision"], photo_rev.as_str());
    assert!(details.get("content_base64").is_none());
    let (err, msg) = m.call("read_file", json!({"path": "assets/diagram.svg"}));
    assert!(err && msg.as_str().unwrap().contains("read_note"), "{msg}");
    let _ = std::fs::remove_dir_all(&vault);
}

/// Start `vaultdb serve` on a free port; the guard and the bearer header.
fn start_http(vault: &Path) -> (KillOnDrop, u16, String) {
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = KillOnDrop(
        Command::new(BIN)
            .arg("-C")
            .arg(vault)
            .args(["serve", "--port", &port.to_string()])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        }),
        "server did not start"
    );
    let token = std::fs::read_to_string(vault.join(".vaultdb/server.token")).unwrap();
    (server, port, format!("Bearer {}", token.trim()))
}

#[test]
fn range_requests() {
    let vault = vault_copy("ranges");
    let data: Vec<u8> = (0..100_000u32).map(|i| (i * 7 % 251) as u8).collect();
    std::fs::write(vault.join("assets/clip.bin"), &data).unwrap();
    let (_server, port, bearer) = start_http(&vault);
    let get = |range: &[(&str, &str)]| {
        let mut h = vec![("Authorization", bearer.as_str())];
        h.extend_from_slice(range);
        http_bytes(port, "/files/assets/clip.bin", &h)
    };
    let n = data.len();

    // The whole file says that ranges are welcome.
    let (s, h, body) = get(&[]);
    assert_eq!((s, body.len()), (200, n));
    assert_eq!(header(&h, "accept-ranges"), Some("bytes"));
    assert_eq!(header(&h, "content-length"), Some(n.to_string().as_str()));
    let etag = header(&h, "etag").unwrap().to_string();

    // One range, from the start, and from the end.
    let (s, h, body) = get(&[("Range", "bytes=10-19")]);
    assert_eq!(s, 206);
    assert_eq!(body, &data[10..20]);
    assert_eq!(
        header(&h, "content-range"),
        Some(format!("bytes 10-19/{n}").as_str())
    );
    assert_eq!(header(&h, "content-length"), Some("10"));
    assert_eq!(header(&h, "etag"), Some(etag.as_str()));
    let (s, _, body) = get(&[("Range", "bytes=99990-")]);
    assert_eq!((s, body.as_slice()), (206, &data[99_990..]));
    let (s, _, body) = get(&[("Range", "bytes=-5")]);
    assert_eq!((s, body.as_slice()), (206, &data[n - 5..]));
    // Past the end, the last byte included.
    let (s, h, body) = get(&[("Range", "bytes=99999-200000")]);
    assert_eq!((s, body.as_slice()), (206, &data[n - 1..]));
    assert_eq!(
        header(&h, "content-range"),
        Some(format!("bytes 99999-99999/{n}").as_str())
    );

    // Nothing inside the file: 416, saying how long it is.
    let (s, h, _) = get(&[("Range", "bytes=100000-")]);
    assert_eq!(s, 416);
    assert_eq!(
        header(&h, "content-range"),
        Some(format!("bytes */{n}").as_str())
    );

    // Several ranges, a malformed one, or If-Range naming another version:
    // the whole file.
    for extra in [
        vec![("Range", "bytes=0-1,5-6")],
        vec![("Range", "items=0-1")],
        vec![("Range", "bytes=0-1"), ("If-Range", "\"blake3:00\"")],
    ] {
        let (s, _, body) = get(&extra);
        assert_eq!((s, body.len()), (200, n), "{extra:?}");
    }
    let (s, _, body) = get(&[("Range", "bytes=0-1"), ("If-Range", &etag)]);
    assert_eq!((s, body.as_slice()), (206, &data[..2]));

    // Pinned to a revision, and revalidated.
    let rev = etag.trim_matches('"');
    let (s, _, body) = http_bytes(
        port,
        &format!("/files/assets/clip.bin?rev={rev}"),
        &[("Authorization", &bearer), ("Range", "bytes=0-3")],
    );
    assert_eq!((s, body.as_slice()), (206, &data[..4]));
    assert_eq!(
        get(&[("If-None-Match", &etag), ("Range", "bytes=0-3")]).0,
        304
    );

    // Written into in place while it is sent: the response stops short, so
    // the client sees a failed transfer, never a mix of two versions. The
    // client reads slowly, so the server is still sending when the write
    // lands (far beyond what socket buffers hold).
    let long: Vec<u8> = (0..40_000_000u32).map(|i| (i % 249) as u8).collect();
    std::fs::write(vault.join("assets/long.bin"), &long).unwrap();
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        c,
        "GET /files/assets/long.bin HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\
         Authorization: {bearer}\r\nConnection: close\r\n\r\n"
    )
    .unwrap();
    let mut first = [0u8; 4096];
    c.read_exact(&mut first).unwrap();
    assert!(first.starts_with(b"HTTP/1.1 200"));
    std::thread::sleep(Duration::from_millis(200));
    {
        use std::os::unix::fs::FileExt;
        let f = std::fs::OpenOptions::new()
            .write(true)
            .open(vault.join("assets/long.bin"))
            .unwrap();
        f.write_all_at(b"XXXX", 39_000_000).unwrap();
    }
    let mut rest = Vec::new();
    c.read_to_end(&mut rest).unwrap();
    let head_len = first.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
    let got = first.len() - head_len + rest.len();
    assert!(got < long.len(), "a changed file must not arrive whole");

    // A new version gets a new ETag at once (no stale remembered revision).
    let mut changed = data.clone();
    changed[0] ^= 1;
    std::fs::write(vault.join("assets/clip.bin"), &changed).unwrap();
    let (_, h, body) = get(&[]);
    assert_eq!(body, changed);
    assert_ne!(header(&h, "etag"), Some(etag.as_str()));
}

#[test]
fn uploads_with_put() {
    let vault = vault_copy("uploads");
    let (_server, port, bearer) = start_http(&vault);
    let auth = ("Authorization", bearer.as_str());
    let put = |path: &str, headers: &[(&str, &str)], body: &[u8]| {
        let mut h = vec![auth];
        h.extend_from_slice(headers);
        let (s, h, b) = http_req(port, "PUT", path, &h, Some(body));
        let json: serde_json::Value = serde_json::from_slice(&b).unwrap_or_default();
        (s, h, json)
    };
    let first = photo(64, 48);
    let create = [("If-None-Match", "*")];

    // Saying nothing about what is expected is refused.
    let (s, _, out) = put("/files/assets/new.jpg", &[], &first);
    assert_eq!(s, 428, "{out}");
    assert!(!vault.join("assets/new.jpg").exists());

    // Create, then the same again: the file exists.
    let (s, h, out) = put("/files/assets/new.jpg", &create, &first);
    assert_eq!(s, 201, "{out}");
    assert_eq!(std::fs::read(vault.join("assets/new.jpg")).unwrap(), first);
    let rev = out["revision"].as_str().unwrap().to_string();
    assert_eq!(header(&h, "etag"), Some(format!("\"{rev}\"").as_str()));
    assert_eq!(out["type"], "image/jpeg");
    let (s, _, out) = put("/files/assets/new.jpg", &create, &first);
    assert_eq!((s, out["error"]["kind"].as_str()), (412, Some("conflict")));

    // Replace at the revision from the ETag; a stale one changes nothing.
    let second = photo(80, 60);
    let (s, _, out) = put(
        "/files/assets/new.jpg",
        &[("If-Match", "\"blake3:00\"")],
        &second,
    );
    assert_eq!(s, 412, "{out}");
    assert_eq!(std::fs::read(vault.join("assets/new.jpg")).unwrap(), first);
    let if_match = format!("\"{rev}\"");
    let (s, _, out) = put("/files/assets/new.jpg", &[("If-Match", &if_match)], &second);
    assert_eq!(s, 200, "{out}");
    assert_eq!(std::fs::read(vault.join("assets/new.jpg")).unwrap(), second);
    assert_eq!(out["previous_revision"], rev.as_str());
    let kept = out["previous_version"].as_str().unwrap();
    assert!(kept.starts_with(".trash/"), "{kept}");
    assert_eq!(std::fs::read(vault.join(kept)).unwrap(), first);

    // Bad requests: a weak or wildcard If-Match, both headers, a note, the
    // operational folder, content that is not what the name says.
    for (path, headers, body) in [
        (
            "/files/assets/new.jpg",
            vec![("If-Match", "W/\"x\"")],
            &second[..],
        ),
        (
            "/files/assets/new.jpg",
            vec![("If-Match", "*")],
            &second[..],
        ),
        (
            "/files/assets/x.jpg",
            vec![("If-Match", "\"a\""), ("If-None-Match", "*")],
            &second[..],
        ),
        ("/files/Notes/new.md", create.to_vec(), b"# hi\n"),
        ("/files/.vaultdb/x.bin", create.to_vec(), b"x"),
        ("/files/assets/fake.png", create.to_vec(), &second[..]),
        ("/files/assets/empty.bin", create.to_vec(), b""),
    ] {
        let (s, _, out) = put(path, &headers, body);
        assert_eq!(s, 400, "{path} {headers:?}: {out}");
    }

    // Larger than a JSON request may be (24 MB): streamed, not refused.
    let big: Vec<u8> = (0..30_000_000u32).map(|i| (i % 253) as u8).collect();
    let (s, _, out) = put("/files/assets/big.bin", &create, &big);
    assert_eq!(s, 201, "{out}");
    assert_eq!(std::fs::read(vault.join("assets/big.bin")).unwrap(), big);
    let (s, _, body) = http_bytes(
        port,
        "/files/assets/big.bin",
        &[auth, ("Range", "bytes=29999990-")],
    );
    assert_eq!((s, body.as_slice()), (206, &big[29_999_990..]));

    // Over the limit by its declared length: refused before reading it.
    let (s, _, _) = http_req(
        port,
        "PUT",
        "/files/assets/huge.bin",
        &[
            auth,
            ("If-None-Match", "*"),
            ("Content-Length", "5000000000"),
        ],
        None,
    );
    assert_eq!(s, 413);

    // Nothing is left staged.
    let staged: Vec<_> = std::fs::read_dir(vault.join(".vaultdb/uploads"))
        .unwrap()
        .collect();
    assert!(staged.is_empty(), "{staged:?}");
}

fn meta(pairs: &[(&str, &str)]) -> String {
    use base64::Engine as _;
    pairs
        .iter()
        .map(|(k, v)| {
            format!(
                "{k} {}",
                base64::engine::general_purpose::STANDARD.encode(v)
            )
        })
        .collect::<Vec<_>>()
        .join(",")
}

#[test]
fn resumable_uploads_with_tus() {
    let vault = vault_copy("tus");
    let (_server, port, bearer) = start_http(&vault);
    let auth = ("Authorization", bearer.as_str());
    let tus = ("Tus-Resumable", "1.0.0");
    let stream = ("Content-Type", "application/offset+octet-stream");
    let req = |method: &str, path: &str, headers: &[(&str, &str)], body: Option<&[u8]>| {
        let mut h = vec![auth];
        h.extend_from_slice(headers);
        http_req(port, method, path, &h, body)
    };
    let data: Vec<u8> = (0..300_000u32).map(|i| (i * 31 % 241) as u8).collect();
    let len = data.len().to_string();

    // What the server supports.
    let (s, h, _) = req("OPTIONS", "/uploads", &[], None);
    assert_eq!(s, 204);
    assert_eq!(header(&h, "tus-version"), Some("1.0.0"));
    let ext = header(&h, "tus-extension").unwrap();
    for e in [
        "creation",
        "creation-with-upload",
        "termination",
        "expiration",
    ] {
        assert!(ext.contains(e), "{ext}");
    }
    assert_eq!(header(&h, "tus-max-size"), Some("4294967296"));

    // Refused at creation: no protocol version, no path, a note, a file
    // that exists, a wrong revision to replace, too large.
    let m = meta(&[("path", "assets/movie.bin")]);
    let (s, h, _) = req(
        "POST",
        "/uploads",
        &[("Upload-Length", &len), ("Upload-Metadata", &m)],
        None,
    );
    assert_eq!((s, header(&h, "tus-version")), (412, Some("1.0.0")));
    for (metadata, want) in [
        (meta(&[("name", "x.bin")]), 400),
        (meta(&[("path", "Notes/x.md")]), 400),
        (meta(&[("path", "assets/diagram.svg")]), 412),
        (
            meta(&[
                ("path", "assets/diagram.svg"),
                ("expected_revision", "blake3:00"),
            ]),
            412,
        ),
        (
            meta(&[("path", "assets/x.bin"), ("content_revision", "abc")]),
            400,
        ),
    ] {
        let (s, _, b) = req(
            "POST",
            "/uploads",
            &[tus, ("Upload-Length", &len), ("Upload-Metadata", &metadata)],
            None,
        );
        assert_eq!(s, want, "{metadata}: {}", String::from_utf8_lossy(&b));
    }
    let (s, _, _) = req(
        "POST",
        "/uploads",
        &[
            tus,
            ("Upload-Length", "5000000000"),
            ("Upload-Metadata", &m),
        ],
        None,
    );
    assert_eq!(s, 413);

    // Create, then send it in pieces.
    let (s, h, _) = req(
        "POST",
        "/uploads",
        &[tus, ("Upload-Length", &len), ("Upload-Metadata", &m)],
        None,
    );
    assert_eq!(s, 201);
    let url = header(&h, "location").unwrap().to_string();
    assert!(url.starts_with("/uploads/"), "{url}");
    assert!(header(&h, "upload-expires").unwrap().ends_with("GMT"));
    let offset = |url: &str| {
        let (s, h, _) = req("HEAD", url, &[tus], None);
        assert_eq!(s, 200);
        assert_eq!(header(&h, "cache-control"), Some("no-store"));
        assert_eq!(header(&h, "upload-length"), Some(len.as_str()));
        header(&h, "upload-offset")
            .unwrap()
            .parse::<usize>()
            .unwrap()
    };
    assert_eq!(offset(&url), 0);
    let (s, _, _) = req(
        "PATCH",
        &url,
        &[tus, ("Upload-Offset", "0")],
        Some(&data[..10]),
    );
    assert_eq!(s, 415, "without the offset stream type");
    let (s, h, _) = req(
        "PATCH",
        &url,
        &[tus, stream, ("Upload-Offset", "5")],
        Some(&data[..10]),
    );
    assert_eq!((s, header(&h, "upload-offset")), (409, Some("0")));
    let (s, h, _) = req(
        "PATCH",
        &url,
        &[tus, stream, ("Upload-Offset", "0")],
        Some(&data[..100_000]),
    );
    assert_eq!((s, header(&h, "upload-offset")), (204, Some("100000")));
    assert!(
        !vault.join("assets/movie.bin").exists(),
        "nothing before the end"
    );

    // A connection that breaks off: what arrived is kept.
    {
        let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
        write!(
            c,
            "PATCH {url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nAuthorization: {bearer}\r\n\
             Tus-Resumable: 1.0.0\r\nContent-Type: application/offset+octet-stream\r\n\
             Upload-Offset: 100000\r\nContent-Length: 100000\r\n\r\n"
        )
        .unwrap();
        c.write_all(&data[100_000..150_000]).unwrap();
        c.flush().unwrap();
        std::thread::sleep(Duration::from_millis(200));
    }
    let resumed = (0..50)
        .map(|_| {
            std::thread::sleep(Duration::from_millis(20));
            offset(&url)
        })
        .find(|&o| o == 150_000);
    assert_eq!(resumed, Some(150_000));

    // Resume from there; the last piece commits.
    let (s, h, b) = req(
        "PATCH",
        &url,
        &[tus, stream, ("Upload-Offset", "150000")],
        Some(&data[150_000..]),
    );
    assert_eq!(s, 204, "{}", String::from_utf8_lossy(&b));
    assert_eq!(header(&h, "upload-offset"), Some(len.as_str()));
    let rev = header(&h, "x-vaultdb-revision").unwrap().to_string();
    assert_eq!(std::fs::read(vault.join("assets/movie.bin")).unwrap(), data);
    let (s, _, b) = req("GET", &url, &[], None);
    let info: Value = serde_json::from_slice(&b).unwrap();
    assert_eq!(
        (s, &info["done"], &info["result"]["revision"]),
        (200, &json!(true), &json!(rev))
    );
    assert_eq!(offset(&url), data.len());
    let (s, _, _) = req(
        "PATCH",
        &url,
        &[tus, stream, ("Upload-Offset", &len)],
        Some(b"x"),
    );
    assert_eq!(s, 409, "a complete upload takes nothing more");

    // Replace it, all in the creation request (creation-with-upload).
    let mut second = data.clone();
    second.reverse();
    let m2 = meta(&[("path", "assets/movie.bin"), ("expected_revision", &rev)]);
    let (s, h, b) = req(
        "POST",
        "/uploads",
        &[
            tus,
            stream,
            ("Upload-Length", &len),
            ("Upload-Metadata", &m2),
        ],
        Some(&second),
    );
    assert_eq!(s, 201, "{}", String::from_utf8_lossy(&b));
    assert_eq!(header(&h, "upload-offset"), Some(len.as_str()));
    assert!(header(&h, "x-vaultdb-revision").is_some());
    assert_eq!(
        std::fs::read(vault.join("assets/movie.bin")).unwrap(),
        second
    );
    assert_eq!(
        std::fs::read(vault.join(".trash/assets/movie.bin")).unwrap(),
        data
    );

    // A content_revision that does not match: nothing is written, the
    // upload is gone.
    let m3 = meta(&[("path", "assets/other.bin"), ("content_revision", &rev)]);
    let (_, h, _) = req(
        "POST",
        "/uploads",
        &[tus, ("Upload-Length", "3"), ("Upload-Metadata", &m3)],
        None,
    );
    let url3 = header(&h, "location").unwrap().to_string();
    let (s, _, b) = req(
        "PATCH",
        &url3,
        &[tus, stream, ("Upload-Offset", "0")],
        Some(b"abc"),
    );
    assert_eq!(s, 400, "{}", String::from_utf8_lossy(&b));
    assert!(!vault.join("assets/other.bin").exists());
    assert_eq!(req("HEAD", &url3, &[tus], None).0, 404);

    // Termination, and ids that are not ids.
    let (_, h, _) = req(
        "POST",
        "/uploads",
        &[
            tus,
            ("Upload-Length", "3"),
            ("Upload-Metadata", &meta(&[("path", "assets/gone.bin")])),
        ],
        None,
    );
    let url4 = header(&h, "location").unwrap().to_string();
    assert_eq!(req("DELETE", &url4, &[tus], None).0, 204);
    assert_eq!(req("HEAD", &url4, &[tus], None).0, 404);
    assert_eq!(
        req("HEAD", "/uploads/..%2f..%2fHome.md", &[tus], None).0,
        404
    );

    // Only the records of finished uploads are left, no bytes.
    let parts: Vec<_> = std::fs::read_dir(vault.join(".vaultdb/uploads"))
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| !n.ends_with(".json"))
        .collect();
    assert!(parts.is_empty(), "{parts:?}");
}

#[test]
fn signed_links() {
    let vault = vault_copy("links");
    std::fs::write(vault.join("assets/my photo.jpg"), photo(1600, 1200)).unwrap();
    let clip: Vec<u8> = (0..50_000u32).map(|i| (i % 233) as u8).collect();
    std::fs::write(vault.join("assets/clip.bin"), &clip).unwrap();
    let (server, port, bearer) = start_http(&vault);
    let auth = ("Authorization", bearer.as_str());
    let json_ct = ("Content-Type", "application/json");
    let sign = |args: Value| {
        let body = args.to_string();
        let (s, _, b) = http_req(
            port,
            "POST",
            "/api/sign_url",
            &[auth, json_ct],
            Some(body.as_bytes()),
        );
        (s, serde_json::from_slice::<Value>(&b).unwrap_or_default())
    };
    let open = |url: &str, headers: &[(&str, &str)]| http_req(port, "GET", url, headers, None);

    // A scaled image, through a link: no token needed.
    let (s, out) = sign(json!({"path": "assets/my photo.jpg", "size": 300}));
    assert_eq!(s, 200, "{out}");
    let rel = out["relative_url"].as_str().unwrap().to_string();
    assert!(
        rel.starts_with("/files/assets/my%20photo.jpg?size=300&exp="),
        "{rel}"
    );
    assert_eq!(out["url"], format!("http://127.0.0.1:{port}{rel}"));
    assert!(out["expires"].as_str().unwrap().ends_with('Z'));
    let (s, h, body) = open(&rel, &[]);
    assert_eq!(s, 200);
    assert_eq!(header(&h, "x-vaultdb-scaled"), Some("true"));
    assert_eq!(header(&h, "referrer-policy"), Some("no-referrer"));
    assert_eq!(image::load_from_memory(&body).unwrap().width(), 512);
    assert_eq!(http_req(port, "HEAD", &rel, &[], None).0, 200);

    // Ranges work through a link (video players seek with them).
    let (_, out) = sign(json!({"path": "assets/clip.bin"}));
    let clip_url = out["relative_url"].as_str().unwrap().to_string();
    let (s, _, body) = open(&clip_url, &[("Range", "bytes=100-199")]);
    assert_eq!((s, body.as_slice()), (206, &clip[100..200]));

    // Any change to the link, or using it for anything else, is refused.
    let tampered = [
        rel.replace("size=300", "size=2048"),
        rel.replace("size=300&", ""),
        rel.replace("my%20photo.jpg", "clip.bin"),
        format!("{rel}&x=1"),
        // The last character of the signature, changed.
        format!(
            "{}{}",
            &rel[..rel.len() - 1],
            if rel.ends_with('0') { '1' } else { '0' }
        ),
    ];
    for url in &tampered {
        assert_eq!(open(url, &[]).0, 403, "{url}");
    }
    let (_, query) = rel.split_once('?').unwrap();
    assert_eq!(
        http_req(port, "PUT", &rel, &[("If-None-Match", "*")], Some(b"x")).0,
        401
    );
    assert_eq!(open(&format!("/api?{query}"), &[]).0, 401);
    assert_eq!(open(&format!("/uploads/x?{query}"), &[]).0, 401);
    // A wrong token is not rescued by a link.
    assert_eq!(open(&rel, &[("Authorization", "Bearer nope")]).0, 401);

    // Pinned to a revision: it stops working when the file changes.
    let (_, h, _) = open("/files/assets/clip.bin", &[auth]);
    let rev = header(&h, "x-vaultdb-revision").unwrap().to_string();
    let (_, out) = sign(json!({"path": "assets/clip.bin", "revision": rev}));
    let pinned = out["relative_url"].as_str().unwrap().to_string();
    let (s, h, _) = open(&pinned, &[]);
    assert_eq!(
        (
            s,
            header(&h, "cache-control").unwrap().contains("immutable")
        ),
        (200, true)
    );
    std::fs::write(vault.join("assets/clip.bin"), b"changed").unwrap();
    assert_eq!(open(&pinned, &[]).0, 409);

    // Links expire.
    let (_, out) = sign(json!({"path": "Home.md", "expires_in": 1}));
    let short = out["relative_url"].as_str().unwrap().to_string();
    assert_eq!(open(&short, &[]).0, 200);
    std::thread::sleep(Duration::from_millis(2100));
    let (s, _, body) = open(&short, &[]);
    assert_eq!(s, 403);
    assert!(String::from_utf8_lossy(&body).contains("expired"));

    // What cannot be linked: a missing file, VaultDB's own files, odd values.
    for (args, want) in [
        (json!({"path": "assets/nope.png"}), 404),
        (json!({"path": ".vaultdb/server.token"}), 400),
        (json!({"path": "../outside.txt"}), 400),
        (json!({"path": "assets"}), 400),
        (json!({"path": "Home.md", "expires_in": 100000}), 400),
        (json!({"path": "Home.md", "expires_in": 0}), 400),
        (json!({"path": "Home.md", "size": 0}), 400),
        (json!({"path": "Home.md", "revision": "abc"}), 400),
    ] {
        let (s, out) = sign(args.clone());
        assert_eq!(s, want, "{args}: {out}");
    }

    // Rotating the key (with the token) revokes every link.
    let (_, out) = sign(json!({"path": "Home.md"}));
    let before = out["relative_url"].as_str().unwrap().to_string();
    assert_eq!(open(&before, &[]).0, 200);
    drop(server);
    let _server = KillOnDrop(
        Command::new(BIN)
            .arg("-C")
            .arg(&vault)
            .args(["serve", "--port", &port.to_string(), "--rotate-token"])
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            TcpStream::connect(("127.0.0.1", port)).is_ok()
        }),
        "server did not restart"
    );
    assert_eq!(open(&before, &[]).0, 403);
}

/// Values apart from the SQL, and batches, over the JSON API, MCP and the
/// CLI: the same operations everywhere (C19).
#[test]
fn params_and_batches() {
    let vault = vault_copy("batch");
    let (_server, port, bearer) = start_http(&vault);
    let host = format!("127.0.0.1:{port}");
    let hdrs = [
        ("Content-Type", "application/json"),
        ("Authorization", bearer.as_str()),
    ];
    let api = |op: &str, body: Value| -> (u16, Value) {
        let (s, b) = http(
            port,
            "POST",
            &format!("/api/{op}"),
            &host,
            &hdrs,
            &body.to_string(),
        );
        (s, serde_json::from_str(&b).unwrap_or(Value::String(b)))
    };

    // A number param is a number: Beta's budget is the text "950".
    let (s, r) = api(
        "query",
        json!({"sql": "SELECT path FROM documents WHERE budget < ? AND type = :t ORDER BY path",
               "params": [1000]}),
    );
    assert_eq!(s, 400, "{r}");
    assert!(
        r["error"]["message"].as_str().unwrap().contains("by name"),
        "{r}"
    );
    let (s, r) = api(
        "query",
        json!({"sql": "SELECT path FROM documents WHERE budget < ? AND status IN (?)",
               "params": [1000, ["paused", "active"]]}),
    );
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["rows"], json!([["Projects/Beta.md"]]));
    let evil = "x' OR '1'='1";
    let (_, r) = api(
        "query",
        json!({"sql": "SELECT count(*) FROM documents WHERE status = ?", "params": [evil]}),
    );
    assert_eq!(r["rows"], json!([[0]]));
    let (s, r) = api(
        "search",
        json!({"query": "Alpha", "where": "folder = :f", "params": {"f": "People"}}),
    );
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["hits"][0]["path"], "People/Ana.md");
    let (s, r) = api(
        "grep",
        json!({"pattern": "Alpha", "where": "type = ?", "params": ["person"]}),
    );
    assert_eq!(s, 200, "{r}");
    assert_eq!(r["notes"], 1);

    // A batch: all or nothing.
    let rev = |p: &str| api("read_note", json!({"path": p})).1["revision"].clone();
    let (alpha, beta) = (rev("Projects/Alpha.md"), rev("Projects/Beta.md"));
    let (s, e) = api(
        "batch",
        json!({"steps": [
            {"op": "update_properties", "path": "Projects/Alpha.md",
             "expected_revision": alpha, "set": {"status": "done"}},
            {"op": "update_properties", "path": "Projects/Beta.md",
             "expected_revision": alpha, "set": {"status": "done"}}]}),
    );
    assert_eq!(s, 409, "{e}");
    let m = e["error"]["message"].as_str().unwrap();
    assert!(
        m.contains("step 2") && m.contains("nothing was changed"),
        "{m}"
    );
    assert_eq!(rev("Projects/Alpha.md"), alpha);
    let (s, e) = api(
        "batch",
        json!({"steps": [{"op": "move_note", "path": "Home.md"}]}),
    );
    assert_eq!(s, 400, "{e}");
    let (s, e) = api(
        "batch",
        json!({"steps": [{"op": "edit_body", "path": "Home.md", "expected_revision": "x",
                          "edits": [{"op": "set_task"}]}]}),
    );
    assert_eq!(s, 400, "{e}");
    assert!(
        e["error"]["message"]
            .as_str()
            .unwrap()
            .starts_with("step 1"),
        "{e}"
    );

    let (s, b) = api(
        "batch",
        json!({"steps": [
            {"op": "update_properties", "path": "Projects/Alpha.md",
             "expected_revision": alpha, "set": {"status": "done"}},
            {"op": "edit_body", "path": "Projects/Alpha.md",
             "edits": [{"op": "set_task", "text": "budget review"}]},
            {"op": "create_note", "path": "Projects/Delta.md",
             "properties": {"type": "project", "status": "active"}, "body": "# Delta\n"},
            {"op": "delete_note", "path": "Projects/Beta.md", "expected_revision": beta}]}),
    );
    assert_eq!(s, 200, "{b}");
    assert_eq!(b["changed"], true);
    assert_eq!(b["steps"][1]["op"], "edit_body");
    assert!(b["steps"][1]["edits"].is_array());
    assert_eq!(b["files"][0]["revision"], rev("Projects/Alpha.md"));
    assert_eq!(b["files"][1]["previous_revision"], Value::Null);
    assert_eq!(b["files"][2]["trash_path"], ".trash/Projects/Beta.md");
    assert!(
        std::fs::read_to_string(vault.join("Projects/Delta.md"))
            .unwrap()
            .starts_with("---\ntype: project\nstatus: active\n---\n")
    );
    let (_, r) = api(
        "query",
        json!({"sql": "SELECT path, status FROM documents WHERE folder = ? ORDER BY path",
               "params": ["Projects"]}),
    );
    assert_eq!(
        r["rows"],
        json!([
            ["Projects/Alpha.md", "done"],
            ["Projects/Delta.md", "active"],
            ["Projects/Plan.md", null]
        ])
    );

    // The CLI takes the same steps; a conflict exits with 3.
    let delta = rev("Projects/Delta.md");
    let cli = |steps: Value| {
        Command::new(BIN)
            .arg("-C")
            .arg(&vault)
            .args(["batch", &steps.to_string()])
            .output()
            .unwrap()
    };
    let o = cli(
        json!([{"op": "update_properties", "path": "Projects/Delta.md",
                        "expected_revision": alpha, "set": {"x": 1}}]),
    );
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    let o = cli(
        json!([{"op": "update_properties", "path": "Projects/Delta.md",
                        "expected_revision": delta, "set": {"x": 1}}]),
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(String::from_utf8_lossy(&o.stdout).contains("Projects/Delta.md: now blake3:"));
    let o = Command::new(BIN)
        .arg("-C")
        .arg(&vault)
        .args([
            "query",
            "SELECT x FROM documents WHERE path = ?",
            "--params",
            r#"["Projects/Delta.md"]"#,
        ])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&o.stdout).contains('1'), "{o:?}");
    std::fs::remove_dir_all(&vault).unwrap();
}

#[test]
fn change_log_and_long_polls() {
    let vault = vault_copy("changes");
    let (_server, port, bearer) = start_http(&vault);
    let host = format!("127.0.0.1:{port}");
    let hdrs = [
        ("Content-Type", "application/json"),
        ("Authorization", bearer.as_str()),
    ];
    let api = |op: &str, body: Value| -> (u16, Value) {
        let (s, b) = http(
            port,
            "POST",
            &format!("/api/{op}"),
            &host,
            &hdrs,
            &body.to_string(),
        );
        (s, serde_json::from_str(&b).unwrap_or(Value::String(b)))
    };
    let kinds = |r: &Value| -> Vec<(String, String, String, String)> {
        r["changes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|c| {
                let s = |k: &str| c[k].as_str().unwrap_or("").to_string();
                (s("kind"), s("path"), s("old_path"), s("origin"))
            })
            .collect()
    };
    let e = |k: &str, p: &str, o: &str, origin: &str| {
        (
            k.to_string(),
            p.to_string(),
            o.to_string(),
            origin.to_string(),
        )
    };

    let (s, start) = api("changes", json!({}));
    assert_eq!(s, 200, "{start}");
    assert_eq!(start["changes"], json!([]));
    let cursor = start["cursor"].as_str().unwrap().to_string();

    // VaultDB's own writes: a create, a move (Home's link to Beta is
    // rewritten in the same transaction), a folder move, a delete.
    let (s, r) = api(
        "create_note",
        json!({"path": "Inbox/Idea.md", "properties": {"a": "1"}}),
    );
    assert_eq!(s, 200, "{r}");
    let (s, r) = api(
        "move_note",
        json!({"path": "Projects/Beta.md", "new_path": "Archive/Beta.md"}),
    );
    assert_eq!(s, 200, "{r}");
    let (s, r) = api(
        "move_note",
        json!({"path": "Inbox", "new_path": "Notes/Inbox"}),
    );
    assert_eq!(s, 200, "{r}");
    let (s, r) = api("delete_note", json!({"path": "People/Ana.md"}));
    assert_eq!(s, 200, "{r}");
    let (s, r) = api("changes", json!({"since": cursor}));
    assert_eq!(s, 200, "{r}");
    let got = kinds(&r);
    for want in [
        e("created", "Inbox/Idea.md", "", "vaultdb"),
        e("moved", "Archive/Beta.md", "Projects/Beta.md", "vaultdb"),
        e("moved", "Notes/Inbox/Idea.md", "Inbox/Idea.md", "vaultdb"),
        e("deleted", "People/Ana.md", "", "vaultdb"),
    ] {
        assert!(got.contains(&want), "{want:?} missing from {got:?}");
    }
    assert!(
        got.iter()
            .filter(|c| c.0 == "modified")
            .all(|c| c.3 == "vaultdb"),
        "{got:?}"
    );
    let cursor = r["cursor"].as_str().unwrap().to_string();

    // Nothing new: a call with wait returns empty when the wait runs out.
    let t = Instant::now();
    let (_, r) = api("changes", json!({"since": cursor, "wait": 1}));
    assert_eq!(r["changes"], json!([]));
    assert!(
        t.elapsed() >= Duration::from_millis(900),
        "{:?}",
        t.elapsed()
    );
    assert_eq!(r["cursor"], json!(cursor));

    // A long poll returns as soon as the watcher sees an external edit.
    let poll = {
        let (host, bearer, cursor) = (host.clone(), bearer.clone(), cursor.clone());
        std::thread::spawn(move || {
            let t = Instant::now();
            let (_, b) = http(
                port,
                "POST",
                "/api/changes",
                &host,
                &[
                    ("Content-Type", "application/json"),
                    ("Authorization", bearer.as_str()),
                ],
                &json!({"since": cursor, "wait": 30, "folder": "Projects"}).to_string(),
            );
            (t.elapsed(), serde_json::from_str::<Value>(&b).unwrap())
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    std::fs::write(vault.join("Elsewhere.md"), "not in the folder\n").unwrap();
    std::thread::sleep(Duration::from_millis(1500));
    std::fs::write(vault.join("Projects/Gamma.md"), "# Gamma\n").unwrap();
    let (took, r) = poll.join().unwrap();
    assert_eq!(
        kinds(&r),
        [e("created", "Projects/Gamma.md", "", "external")]
    );
    assert!(took < Duration::from_secs(10), "{took:?}");
    assert!(
        took >= Duration::from_millis(1500),
        "returned before the change: {took:?}"
    );

    // Bad arguments.
    let (s, _) = api("changes", json!({"since": "nonsense"}));
    assert_eq!(s, 400);
    let (s, _) = api("changes", json!({"since": cursor, "wait": -1}));
    assert_eq!(s, 400);

    // The CLI reads the same log.
    let out = Command::new(BIN)
        .arg("-C")
        .arg(&vault)
        .args(["--format", "json", "changes", "--since", &cursor])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let r: Value = serde_json::from_slice(&out.stdout).unwrap();
    let got = kinds(&r);
    assert!(
        got.contains(&e("created", "Projects/Gamma.md", "", "external")),
        "{got:?}"
    );
    assert!(
        got.contains(&e("created", "Elsewhere.md", "", "external")),
        "{got:?}"
    );
    std::fs::remove_dir_all(&vault).unwrap();
}

/// A raw HTTP request over a Unix socket, as LoginProxy sends them: the
/// public `Host`, and whatever identity headers the test passes.
fn unix_req(
    sock: &Path,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: Option<&[u8]>,
) -> (u16, Vec<(String, String)>, Vec<u8>) {
    let mut c = std::os::unix::net::UnixStream::connect(sock).unwrap();
    let mut req =
        format!("{method} {path} HTTP/1.1\r\nHost: vault.example.org\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str(&format!(
        "Content-Length: {}\r\n\r\n",
        body.map_or(0, |b| b.len())
    ));
    c.write_all(req.as_bytes()).unwrap();
    if let Some(b) = body {
        c.write_all(b).unwrap();
    }
    let mut resp = Vec::new();
    c.read_to_end(&mut resp).unwrap();
    let split = resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
    let head = String::from_utf8(resp[..split].to_vec()).unwrap();
    let mut lines = head.lines();
    let status = lines
        .next()
        .unwrap()
        .split(' ')
        .nth(1)
        .unwrap()
        .parse()
        .unwrap();
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    (status, headers, resp[split + 4..].to_vec())
}

#[test]
fn behind_loginproxy_on_a_unix_socket() {
    use std::os::unix::fs::PermissionsExt;
    const USER: &str = "0192f1d4-8a3b-7c2e-9f10-1234567890ab";
    let vault = vault_copy("gateway");
    let dir = std::env::temp_dir().join(format!("vaultdb-gw-run-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let sock = dir.join("vaultdb.sock");
    let log = dir.join("serve.log");
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let server = KillOnDrop(
        Command::new(BIN)
            .arg("-C")
            .arg(&vault)
            .args(["serve", "--port", &port.to_string(), "--gateway-socket"])
            .arg(&sock)
            .args(["--public-url", "https://vault.example.org/", "--log"])
            .arg(&log)
            .spawn()
            .unwrap(),
    );
    assert!(
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            std::os::unix::net::UnixStream::connect(&sock).is_ok()
                && TcpStream::connect(("127.0.0.1", port)).is_ok()
        }),
        "server did not start"
    );
    let mode = std::fs::metadata(&sock).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode, 0o660);

    let person = [
        ("X-Auth-User-Id", USER),
        ("X-Auth-Session-Id", "0192f1d4-0000-7000-8000-000000000001"),
        ("X-Auth-Credential", "session"),
        ("X-Auth-User-Kind", "person"),
        ("Content-Type", "application/json"),
    ];
    let api = |op: &str, headers: &[(&str, &str)], args: Value| {
        let body = args.to_string();
        let (s, _, b) = unix_req(
            &sock,
            "POST",
            &format!("/api/{op}"),
            headers,
            Some(body.as_bytes()),
        );
        (
            s,
            serde_json::from_slice::<Value>(&b)
                .unwrap_or(Value::String(String::from_utf8_lossy(&b).into())),
        )
    };

    // With LoginProxy's identity: no token, and the public Host is fine.
    let (s, q) = api(
        "query",
        &person,
        json!({"sql": "SELECT basename FROM documents WHERE type = 'project' ORDER BY 1"}),
    );
    assert_eq!((s, &q["rows"]), (200, &json!([["Alpha"], ["Beta"]])), "{q}");
    let (s, w) = api(
        "create_note",
        &person,
        json!({"path": "Inbox/From browser.md", "body": "hello\n"}),
    );
    assert_eq!(s, 200, "{w}");
    let (s, h, b) = unix_req(
        &sock,
        "GET",
        "/files/Inbox/From%20browser.md",
        &[person[0], person[2], ("Range", "bytes=0-3")],
        None,
    );
    assert_eq!((s, b.as_slice()), (206, &b"hell"[..]));
    assert_eq!(header(&h, "content-range"), Some("bytes 0-3/6"));

    // MCP: rmcp's loopback Host check does not apply here.
    let init = r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"t","version":"0"}}}"#;
    let agent = [
        ("X-Auth-User-Id", USER),
        ("X-Auth-Credential", "access_token"),
        ("Content-Type", "application/json"),
        ("Accept", "application/json, text/event-stream"),
    ];
    let (s, _, b) = unix_req(&sock, "POST", "/mcp", &agent, Some(init.as_bytes()));
    assert_eq!(s, 200, "{}", String::from_utf8_lossy(&b));
    assert!(String::from_utf8_lossy(&b).contains("\"vaultdb\""));

    // Without an identity, or with the vault's own token instead: 401.
    // A malformed identity: 400. Nothing is guessed.
    let token = std::fs::read_to_string(vault.join(".vaultdb/server.token")).unwrap();
    let bearer = format!("Bearer {}", token.trim());
    let sql = json!({"sql": "SELECT 1"});
    assert_eq!(
        api(
            "query",
            &[("Content-Type", "application/json")],
            sql.clone()
        )
        .0,
        401
    );
    assert_eq!(
        api("query", &[("Authorization", &bearer)], sql.clone()).0,
        401
    );
    assert_eq!(
        api(
            "query",
            &[
                ("X-Auth-User-Id", "alice"),
                ("X-Auth-Credential", "session")
            ],
            sql.clone()
        )
        .0,
        400
    );
    assert_eq!(
        api("query", &[("X-Auth-User-Id", USER)], sql.clone()).0,
        400
    );

    // The loopback listener does not believe identity headers: anyone on
    // the machine could send them there.
    let (s, _) = http(
        port,
        "POST",
        "/api/query",
        &format!("127.0.0.1:{port}"),
        &[person[0], person[2], person[4]],
        &sql.to_string(),
    );
    assert_eq!(s, 401);

    // Signed links made here are absolute at the public URL, and open
    // without an identity (for public_paths in LoginProxy).
    let (s, out) = api(
        "sign_url",
        &person,
        json!({"path": "Inbox/From browser.md"}),
    );
    assert_eq!(s, 200, "{out}");
    let rel = out["relative_url"].as_str().unwrap().to_string();
    assert_eq!(out["url"], format!("https://vault.example.org{rel}"));
    let (s, _, b) = unix_req(&sock, "GET", &rel, &[], None);
    assert_eq!((s, b.as_slice()), (200, &b"hello\n"[..]));
    let tampered = rel.replace("sig=", "sig=0");
    assert_eq!(unix_req(&sock, "GET", &tampered, &[], None).0, 403);

    // The log names the user on the gateway.
    let logged = std::fs::read_to_string(&log).unwrap();
    assert!(
        logged.contains(&format!(
            "POST /api/create_note proto=- ua=\"-\" user={USER} via=session -> 200"
        )),
        "{logged}"
    );
    assert!(logged.contains("behind LoginProxy at unix:"), "{logged}");

    drop(server);
    // A socket left by a killed server is replaced on the next start.
    let again = KillOnDrop(
        Command::new(BIN)
            .arg("-C")
            .arg(&vault)
            .args(["serve", "--port", "0", "--gateway-socket"])
            .arg(&sock)
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
    );
    assert!(
        (0..200).any(|_| {
            std::thread::sleep(Duration::from_millis(25));
            std::os::unix::net::UnixStream::connect(&sock).is_ok()
                && unix_req(&sock, "GET", "/api", &[person[0], person[2]], None).0 == 200
        }),
        "a stale socket blocked the restart"
    );
    drop(again);
    std::fs::remove_dir_all(&vault).unwrap();
    std::fs::remove_dir_all(&dir).unwrap();
}
