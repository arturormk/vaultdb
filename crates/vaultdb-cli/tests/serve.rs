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
            "update_properties",
            "vault_info"
        ]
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
    let mut c = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut req = format!("GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n");
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    c.write_all(req.as_bytes()).unwrap();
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
