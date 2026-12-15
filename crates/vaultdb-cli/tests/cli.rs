//! The `vaultdb` binary on a copy of a committed fixture.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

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

fn vaultdb(vault: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vaultdb"))
        .arg("-C")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

fn vaultdb_stdin(vault: &Path, args: &[&str], input: &str) -> Output {
    let mut c = Command::new(env!("CARGO_BIN_EXE_vaultdb"))
        .arg("-C")
        .arg(vault)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    c.stdin.take().unwrap().write_all(input.as_bytes()).unwrap();
    c.wait_with_output().unwrap()
}

fn json(o: &Output) -> serde_json::Value {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn index_query_search_info() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault");
    let vault: PathBuf = std::env::temp_dir().join(format!("vaultdb-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault);
    copy_dir(&fixture, &vault);

    let r = json(&vaultdb(&vault, &["--format", "json", "index"]));
    assert_eq!(
        (
            r["files"].as_u64(),
            r["documents"].as_u64(),
            r["rebuilt"].as_bool()
        ),
        (Some(11), Some(9), Some(true))
    );
    assert!(vault.join(".vaultdb/index.sqlite").exists());

    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "query",
            "SELECT basename, status FROM documents WHERE type = 'project' ORDER BY basename",
        ],
    ));
    assert_eq!(
        r["rows"],
        serde_json::json!([{"basename": "Alpha", "status": "active"}, {"basename": "Beta", "status": "paused"}])
    );

    let o = vaultdb(
        &vault,
        &[
            "query",
            "SELECT path FROM links WHERE status = 'unresolved'",
        ],
    );
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("Home.md") && text.ends_with("1 row\n"),
        "{text}"
    );

    let o = vaultdb(
        &vault,
        &[
            "query",
            "--explain",
            "SELECT path FROM documents WHERE budget > 1000",
        ],
    );
    assert!(String::from_utf8(o.stdout).unwrap().contains("as_number("));

    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "search",
            "budget review",
            "-w",
            "type = 'project'",
        ],
    ));
    assert_eq!(r["hits"][0]["path"], "Projects/Alpha.md");
    assert_eq!(r["hits"][0]["heading"], "Risks");
    assert_eq!(r["hits"][0]["matched"], serde_json::json!(["text"]));
    assert_eq!(r["partial"], false);

    // No match: exit code 1. A partial match explains itself and also exits 1;
    // --any accepts it.
    assert_eq!(
        vaultdb(&vault, &["search", "zzzqqq"]).status.code(),
        Some(1)
    );
    let o = vaultdb(&vault, &["search", "budget zzzqqq"]);
    assert_eq!(o.status.code(), Some(1));
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.starts_with(
            "No note matches all 2 groups of the query: budget (1 note) AND zzzqqq (0 notes)."
        ),
        "{text}"
    );
    assert!(
        text.contains("Projects/Alpha.md:11-13 § Risks  (in text; missing zzzqqq)"),
        "{text}"
    );
    assert_eq!(
        vaultdb(&vault, &["search", "--any", "budget zzzqqq"])
            .status
            .code(),
        Some(0)
    );

    // grep: literal by default, regex on request, `where`, caps and counts.
    let o = vaultdb(&vault, &["grep", "[ ] budget"]);
    assert_eq!(o.status.code(), Some(0));
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(text.starts_with("Projects/Alpha.md:13 § Risks\n"), "{text}");
    assert!(
        text.contains("  >   13  - [[ ] budget] review #finance"),
        "{text}"
    );
    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "grep",
            "-E",
            r"\[\[\w+\]\]",
            "--limit",
            "2",
        ],
    ));
    assert_eq!(
        (
            r["truncated"].as_bool(),
            r["hits"].as_array().unwrap().len()
        ),
        (Some(true), 2)
    );
    assert!(r["matches"].as_u64().unwrap() > 2, "{r}");
    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "grep",
            "-w",
            "folder = 'People'",
            "alpha",
        ],
    ));
    assert_eq!(
        (r["notes"].as_u64(), r["hits"][0]["path"].as_str()),
        (Some(1), Some("People/Ana.md"))
    );
    assert_eq!(
        vaultdb(&vault, &["grep", "-s", "ALPHA"]).status.code(),
        Some(1)
    );
    assert_eq!(vaultdb(&vault, &["grep", "-E", "("]).status.code(), Some(2));

    // Errors: exit code 2, message on stderr, nothing written.
    let o = vaultdb(&vault, &["query", "DELETE FROM documents"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("only SELECT"));

    let r = json(&vaultdb(&vault, &["--format", "json", "info"]));
    assert_eq!(
        (
            r["documents"].as_i64(),
            r["conflict_copies"].as_i64(),
            r["unresolved_links"].as_i64()
        ),
        (Some(9), Some(1), Some(2))
    );

    // Control characters in file names never reach the terminal.
    std::fs::write(vault.join("evil\x1b]0;pwned\x07.md"), "escape test\n").unwrap();
    let o = vaultdb(
        &vault,
        &[
            "query",
            "SELECT path FROM documents WHERE path LIKE 'evil%'",
        ],
    );
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("evil]0;pwned.md") && !text.contains('\x1b') && !text.contains('\x07'),
        "{text:?}"
    );
    let o = vaultdb(&vault, &["search", "escape"]);
    assert!(!String::from_utf8(o.stdout).unwrap().contains('\x1b'));

    std::fs::remove_dir_all(&vault).unwrap();
}

#[test]
fn read_and_write_commands() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault");
    let vault: PathBuf =
        std::env::temp_dir().join(format!("vaultdb-cli-write-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault);
    copy_dir(&fixture, &vault);
    let note = "Projects/Alpha.md";

    let d = json(&vaultdb(&vault, &["--format", "json", "read", note]));
    let rev = d["revision"].as_str().unwrap().to_string();
    assert_eq!(d["properties"]["status"], "active");
    // Same field names as the API's read_note.
    assert_eq!(d["frontmatter"], "ok");
    assert!(
        d.get("props").is_none() && d.get("fm_status").is_none(),
        "{d}"
    );
    let whole = std::fs::read_to_string(vault.join(note)).unwrap();
    let body = String::from_utf8(vaultdb(&vault, &["read", "--body", note]).stdout).unwrap();
    assert!(
        body.starts_with("# Alpha") && whole.ends_with(&body),
        "{body}"
    );
    assert_eq!(d["body_line"], 7);
    // Several paths: headers between files; JSON {notes, errors}; exit 2 if any fail.
    let o = vaultdb(&vault, &["read", "--body", note, "Projects/Beta.md"]);
    assert_eq!(o.status.code(), Some(0));
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.starts_with("==> Projects/Alpha.md <==\n# Alpha"),
        "{text}"
    );
    assert!(text.contains("\n\n==> Projects/Beta.md <==\n"), "{text}");
    let o = vaultdb(&vault, &["--format", "json", "read", note, "Nope.md"]);
    assert_eq!(o.status.code(), Some(2));
    let r: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(r["notes"][0]["path"], note);
    assert_eq!(r["errors"][0]["path"], "Nope.md");

    // Typed values: JSON when it parses, text otherwise.
    let w = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "set",
            note,
            "status=done",
            "budget=1500",
            "owners=[\"Ana\"]",
            "--expect",
            &rev,
        ],
    ));
    assert_eq!(
        (w["changed"].as_bool(), w["previous"].as_str()),
        (Some(true), Some(rev.as_str()))
    );
    let text = std::fs::read_to_string(vault.join(note)).unwrap();
    assert!(
        text.contains("status: done\nbudget: 1500\n") && text.contains("owners:\n  - Ana\n"),
        "{text}"
    );
    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "query",
            "SELECT status, budget FROM documents WHERE basename = 'Alpha'",
        ],
    ));
    assert_eq!(
        r["rows"],
        serde_json::json!([{"status": "done", "budget": "1500"}])
    );

    // The old revision is stale now: exit code 3, file untouched.
    let o = vaultdb(&vault, &["set", note, "status=again", "--expect", &rev]);
    assert_eq!(
        o.status.code(),
        Some(3),
        "{}",
        String::from_utf8_lossy(&o.stderr)
    );
    assert!(String::from_utf8_lossy(&o.stderr).contains("conflict"));
    assert_eq!(std::fs::read_to_string(vault.join(note)).unwrap(), text);

    for args in [
        vec!["unset", note, "owners"],
        vec!["append", note, "tags=x"],
        vec!["remove-item", note, "tags", "0"],
        vec!["rename-prop", note, "budget", "cost"],
        vec!["set", note, "--string", "code=007"],
    ] {
        let o = vaultdb(&vault, &args);
        assert!(
            o.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&o.stderr)
        );
    }
    let d = json(&vaultdb(&vault, &["--format", "json", "read", note]));
    assert_eq!(
        d["properties"],
        serde_json::json!({"type": "project", "status": "done", "cost": "1500", "due": "2026-03-01", "tags": [], "code": "007"})
    );

    // Whole-file replacement needs the current revision.
    let rev = d["revision"].as_str().unwrap();
    assert_eq!(
        vaultdb_stdin(&vault, &["write", note], "x").status.code(),
        Some(2)
    );
    let o = vaultdb_stdin(&vault, &["write", note, "--expect", rev], "# Replaced\n");
    assert!(o.status.success());
    assert_eq!(
        String::from_utf8(vaultdb(&vault, &["read", note]).stdout).unwrap(),
        "# Replaced\n"
    );

    // Create, from arguments and from stdin; never over an existing file.
    let o = vaultdb(
        &vault,
        &[
            "create",
            "Inbox/Idea.md",
            "type=idea",
            "--body",
            "Think about [[Home]].\n",
        ],
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(
        std::fs::read_to_string(vault.join("Inbox/Idea.md")).unwrap(),
        "---\ntype: idea\n---\nThink about [[Home]].\n"
    );
    assert_eq!(
        vaultdb_stdin(&vault, &["create", "Inbox/Idea.md", "--stdin"], "again")
            .status
            .code(),
        Some(2)
    );
    let o = vaultdb(
        &vault,
        &[
            "query",
            "SELECT path FROM links WHERE resolved = 'Home.md' AND path LIKE 'Inbox/%'",
        ],
    );
    assert!(
        String::from_utf8(o.stdout)
            .unwrap()
            .contains("Inbox/Idea.md")
    );

    // The include list is configurable: a hidden folder joins the vault.
    std::fs::create_dir_all(vault.join(".notes")).unwrap();
    std::fs::write(vault.join(".notes/Hidden.md"), "hidden\n").unwrap();
    let count = |extra: &[&str]| {
        let mut args = vec!["--format", "json"];
        args.extend_from_slice(extra);
        args.extend_from_slice(&[
            "query",
            "SELECT count(*) AS n FROM files WHERE path LIKE '.%'",
        ]);
        json(&vaultdb(&vault, &args))["rows"][0]["n"]
            .as_i64()
            .unwrap()
    };
    assert_eq!(count(&[]), 1); // .agents/AGENTS.md
    assert_eq!(count(&["--include-hidden", ".agents,.notes"]), 2);
    assert_eq!(count(&["--include-hidden", ""]), 0);

    // Paths outside the vault or into protected folders are refused.
    for p in ["../x.md", ".obsidian/x.md"] {
        assert_eq!(
            vaultdb(&vault, &["create", p]).status.code(),
            Some(2),
            "{p}"
        );
    }
    std::fs::remove_dir_all(&vault).unwrap();
}

#[test]
fn body_edit_commands() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault");
    let vault: PathBuf =
        std::env::temp_dir().join(format!("vaultdb-cli-body-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault);
    copy_dir(&fixture, &vault);
    let note = "Todo.md";
    let o = vaultdb(&vault, &["create", note, "--body", "# Todo\n- [ ] a\n"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));

    let w = json(&vaultdb(&vault, &["--format", "json", "task", note, "2"]));
    assert_eq!(
        w["edits"],
        serde_json::json!([{"line_start": 2, "line_end": 2}])
    );
    let rev = w["revision"].as_str().unwrap().to_string();
    // Edits from standard input, one object or a list.
    let o = vaultdb_stdin(
        &vault,
        &["edit", note, "--expect", &rev],
        r#"{"op": "append", "heading": "Todo", "text": "- [ ] b"}"#,
    );
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert_eq!(
        std::fs::read_to_string(vault.join(note)).unwrap(),
        "# Todo\n- [x] a\n- [ ] b\n"
    );
    // A stale revision is a conflict (exit 3); a bad edit is an error (exit 2).
    let o = vaultdb(
        &vault,
        &[
            "edit",
            note,
            "--expect",
            &rev,
            r#"[{"op":"set_task","line":3}]"#,
        ],
    );
    assert_eq!(o.status.code(), Some(3));
    let o = vaultdb(&vault, &["task", note, "1"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("line 1 is not a task"));
    let o = vaultdb(&vault, &["edit", note, r#"[{"op":"sett_task","line":3}]"#]);
    assert_eq!(o.status.code(), Some(2));
    // By text, with a hint on stderr for a box ticked by replace_text.
    let o = vaultdb(&vault, &["task", note, "B"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let o = vaultdb(
        &vault,
        &[
            "edit",
            note,
            r#"{"op":"replace_text","old":"- [x] b","new":"- [ ] b"}"#,
        ],
    );
    assert!(o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("hint: edit 1 (replace_text)"));
    let o = vaultdb(&vault, &["task", note, "2", "--open"]);
    assert!(o.status.success());
    assert_eq!(
        std::fs::read_to_string(vault.join(note)).unwrap(),
        "# Todo\n- [ ] a\n- [ ] b\n"
    );
    std::fs::remove_dir_all(&vault).unwrap();
}

#[test]
fn move_and_delete_commands() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault");
    let vault: PathBuf =
        std::env::temp_dir().join(format!("vaultdb-cli-mv-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault);
    copy_dir(&fixture, &vault);
    let o = vaultdb(&vault, &["mv", "People/Ana.md", "Team/"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.starts_with("moved People/Ana.md -> Team/Ana.md "),
        "{out}"
    );
    // [[Ana]] still finds the note by name: nothing else had to change.
    assert_eq!(out.lines().count(), 1, "{out}");

    let m = json(&vaultdb(
        &vault,
        &["--format", "json", "mv", "Team/Ana.md", "Team/Ana Lopez.md"],
    ));
    assert_eq!(m["updated_notes"][0]["path"], "Home.md");
    assert_eq!(
        m["updated_notes"][0]["links"][0],
        serde_json::json!({"line": 4, "old": "\"[[Ana]]\"", "new": "\"[[Ana Lopez]]\""})
    );
    // Stale revision: exit 3. Occupied target: exit 2. Nothing moved.
    let o = vaultdb(
        &vault,
        &["mv", "Home.md", "Start.md", "--expect", "blake3:0"],
    );
    assert_eq!(o.status.code(), Some(3));
    let o = vaultdb(&vault, &["mv", "Home.md", "Projects/Beta.md"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(vault.join("Home.md").exists());

    let o = vaultdb(&vault, &["rm", "Projects/Beta.md"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.contains("moved Projects/Beta.md to .trash/Projects/Beta.md"),
        "{out}"
    );
    assert!(
        out.contains("still linked from (those links now point nowhere): Home.md"),
        "{out}"
    );
    let o = vaultdb(&vault, &["rm", "--permanent", ".trash/Projects/Beta.md"]);
    assert_eq!(
        o.status.code(),
        Some(2),
        "the trash is not part of the vault"
    );
    // Folders: moved with everything in them; deleted into the trash only.
    let o = vaultdb(&vault, &["mv", "Projects", "Work/Projects"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let out = String::from_utf8_lossy(&o.stdout);
    assert!(
        out.starts_with("moved Projects -> Work/Projects (3 files)"),
        "{out}"
    );
    assert!(vault.join("Work/Projects/Alpha.md").exists());
    let o = vaultdb(&vault, &["rm", "--permanent", "Work"]);
    assert_eq!(o.status.code(), Some(2));
    let o = vaultdb(&vault, &["rm", "Work"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(vault.join(".trash/Work/Projects/Alpha.md").exists());
    let o = vaultdb(&vault, &["rm", "--permanent", "Archive/Plan.md"]);
    assert!(o.status.success());
    assert!(!vault.join("Archive/Plan.md").exists());
    std::fs::remove_dir_all(&vault).unwrap();
}
