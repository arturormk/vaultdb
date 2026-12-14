//! Writes through the engine, on a copy of a committed fixture.

use std::path::{Path, PathBuf};

use serde_json::json;
use vaultdb_engine::{BodyEdit, Error, LineRange, Options, Target, Value, Vault};
use vaultdb_write::Op;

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

struct Tmp(PathBuf);
impl Drop for Tmp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn vault(test: &str) -> (Tmp, Vault) {
    let dir = std::env::temp_dir().join(format!("vaultdb-engine-{test}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault"),
        &dir,
    );
    let mut v = Vault::open(&dir, Options::default()).unwrap();
    v.sync(false).unwrap();
    (Tmp(dir), v)
}

fn set(key: &str, value: Value) -> Op {
    Op::Set {
        key: key.into(),
        value,
    }
}

fn rows(v: &Vault, sql: &str) -> serde_json::Value {
    json!(v.query(sql, 100).unwrap().rows)
}

/// Files in the vault other than the index's.
fn files(dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).unwrap() {
            let p = e.unwrap().path();
            if p.ends_with(".vaultdb") {
                continue;
            }
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p.strip_prefix(dir).unwrap().to_string_lossy().into_owned());
            }
        }
    }
    out.sort();
    out
}

#[test]
fn edits_are_targeted_and_visible_at_once() {
    let (t, mut v) = vault("edit");
    let note = "Projects/Gamma.md";
    let original = "---\n# keep this comment\ntype: project   # trailing comment\nstatus: draft\nbudget: 10\n---\nBody.\n";
    v.create(note, original).unwrap();
    let doc = v.read(note).unwrap();
    assert_eq!(doc.props["status"], "draft");

    let w = v
        .edit(
            note,
            &[
                set("status", Value::str("active")),
                Op::Append {
                    key: "tags".into(),
                    item: Value::str("new"),
                },
            ],
            Some(&doc.revision),
        )
        .unwrap();
    assert!(w.changed && w.preserved.is_none() && w.index_warning.is_none());
    assert_eq!(w.previous.as_deref(), Some(doc.revision.as_str()));
    let after = std::fs::read_to_string(t.0.join(note)).unwrap();
    assert_eq!(
        after,
        original
            .replace("status: draft", "status: active")
            .replace("budget: 10\n", "budget: 10\ntags:\n  - new\n")
    );
    assert_eq!(w.revision, v.read(note).unwrap().revision);
    // Read-your-writes: the index already has it.
    assert_eq!(
        rows(
            &v,
            "SELECT status, tags FROM documents WHERE basename = 'Gamma'"
        ),
        json!([["active", "[\"new\"]"]])
    );

    // An edit that changes nothing writes nothing.
    let w2 = v
        .edit(note, &[set("status", Value::str("active"))], None)
        .unwrap();
    assert!(!w2.changed);
    assert_eq!(w2.revision, w.revision);
}

#[test]
fn stale_revisions_are_conflicts() {
    let (t, mut v) = vault("stale");
    let note = "Projects/Alpha.md";
    let before = files(&t.0);
    let read = v.read(note).unwrap();
    // Someone else saves the note after we read it.
    let theirs = read.content.replace("status: active", "status: theirs");
    std::fs::write(t.0.join(note), &theirs).unwrap();

    let e = v
        .edit(
            note,
            &[set("status", Value::str("mine"))],
            Some(&read.revision),
        )
        .unwrap_err();
    let Error::Conflict {
        current, proposal, ..
    } = &e
    else {
        panic!("{e}")
    };
    assert_eq!(
        current.as_deref(),
        Some(vaultdb_core::revision(theirs.as_bytes()).as_str())
    );
    assert!(proposal.is_none());
    assert!(e.to_string().contains("nothing was written"));
    let e = v.write(note, "replaced\n", &read.revision).unwrap_err();
    assert!(matches!(e, Error::Conflict { .. }));
    assert_eq!(std::fs::read_to_string(t.0.join(note)).unwrap(), theirs);

    // Without an expected revision, a targeted edit applies to what is there now.
    v.edit(note, &[set("status", Value::str("mine"))], None)
        .unwrap();
    let now = std::fs::read_to_string(t.0.join(note)).unwrap();
    assert_eq!(now, theirs.replace("status: theirs", "status: mine"));
    // No stray temp or conflict files.
    assert_eq!(files(&t.0), before);
}

#[test]
fn body_edits_are_targeted_verified_and_indexed() {
    let (t, mut v) = vault("body");
    let before = files(&t.0);
    let note = "Projects/Todo.md";
    let original =
        "---\ntype: list # comment\n---\n# Todo\n- [ ] milk\n- [ ] eggs\n\n# Log\nday 1\n";
    v.create(note, original).unwrap();
    let rev = v.read(note).unwrap().revision;
    let (w, report) = v
        .edit_body(
            note,
            &[
                BodyEdit::SetTask {
                    text: None,
                    line: Some(5),
                    done: true,
                },
                BodyEdit::Append {
                    target: Some(Target {
                        heading: Some("Todo".into()),
                        line: None,
                    }),
                    text: "- [ ] bread".into(),
                },
            ],
            Some(&rev),
        )
        .unwrap();
    assert!(w.changed);
    assert_eq!(
        std::fs::read_to_string(t.0.join(note)).unwrap(),
        original
            .replace("- [ ] milk", "- [x] milk")
            .replace("eggs\n", "eggs\n- [ ] bread\n")
    );
    assert!(report.hints.is_empty());
    assert_eq!(
        report.ranges,
        [
            LineRange {
                line_start: 5,
                line_end: 5
            },
            LineRange {
                line_start: 7,
                line_end: 7
            }
        ]
    );
    // Read-your-writes.
    assert_eq!(
        rows(
            &v,
            "SELECT line, status, text FROM tasks WHERE path = 'Projects/Todo.md' ORDER BY line"
        ),
        json!([[5, "x", "milk"], [6, " ", "eggs"], [7, " ", "bread"]])
    );

    // The old revision is now stale: nothing is written.
    let e = v
        .edit_body(
            note,
            &[BodyEdit::SetTask {
                text: None,
                line: Some(6),
                done: true,
            }],
            Some(&rev),
        )
        .unwrap_err();
    assert!(matches!(e, Error::Conflict { .. }), "{e}");
    // A refused edit names the path and the reason, and writes nothing.
    let e = v
        .edit_body(
            note,
            &[BodyEdit::SetTask {
                text: None,
                line: Some(4),
                done: true,
            }],
            Some(&w.revision),
        )
        .unwrap_err();
    assert!(matches!(e, Error::Edit { .. }), "{e}");
    assert!(e.to_string().contains("line 4 is not a task"), "{e}");
    assert_eq!(v.read(note).unwrap().revision, w.revision);
    // Already done: nothing written.
    let (w2, _) = v
        .edit_body(
            note,
            &[BodyEdit::SetTask {
                text: None,
                line: Some(5),
                done: true,
            }],
            Some(&w.revision),
        )
        .unwrap();
    assert!(!w2.changed);
    std::fs::remove_file(t.0.join(note)).unwrap();
    assert_eq!(files(&t.0), before);
}

#[test]
fn whole_file_write_and_create() {
    let (t, mut v) = vault("write");
    let note = "Projects/Beta.md";
    let rev = v.read(note).unwrap().revision;
    let w = v
        .write(
            note,
            "---\ntype: project\nstatus: rewritten\n---\nNew body.\n",
            &rev,
        )
        .unwrap();
    assert_eq!(w.previous.as_deref(), Some(rev.as_str()));
    assert_eq!(
        rows(&v, "SELECT status FROM documents WHERE basename = 'Beta'"),
        json!([["rewritten"]])
    );

    let e = v.create(note, "x").unwrap_err();
    assert!(matches!(e, Error::AlreadyExists(_)), "{e}");
    v.create("New/Deep/Note.md", "# Hello\n[[Home]]\n").unwrap();
    assert_eq!(
        rows(
            &v,
            "SELECT resolved FROM links WHERE path = 'New/Deep/Note.md'"
        ),
        json!([["Home.md"]])
    );
    assert!(t.0.join("New/Deep/Note.md").is_file());
}

#[test]
fn unsafe_paths_and_edits_are_refused() {
    let (t, mut v) = vault("refuse");
    let before = files(&t.0);
    for p in [
        "../escape.md",
        "/etc/passwd.md",
        "a/../b.md",
        "./Home.md",
        "",
        "notes.txt",
        "Home",
        "a\\b.md",
    ] {
        assert!(
            matches!(v.create(p, "x"), Err(Error::InvalidPath(_))),
            "{p}"
        );
    }
    for p in [
        ".obsidian/x.md",
        ".vaultdb/x.md",
        "sub/.git/x.md",
        ".cache/x.md",
        "node_modules/x.md",
        "a/__pycache__/x.md",
    ] {
        assert!(matches!(v.create(p, "x"), Err(Error::Protected(_))), "{p}");
    }
    #[cfg(unix)]
    {
        let outside = t.0.with_extension("outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("secret.md"), "---\na: 1\n---\n").unwrap();
        std::os::unix::fs::symlink(&outside, t.0.join("link")).unwrap();
        std::os::unix::fs::symlink(outside.join("secret.md"), t.0.join("Secret.md")).unwrap();
        assert!(matches!(
            v.read("link/secret.md"),
            Err(Error::OutsideVault(_))
        ));
        assert!(matches!(
            v.create("link/new.md", "x"),
            Err(Error::OutsideVault(_))
        ));
        assert!(matches!(
            v.edit("Secret.md", &[set("a", Value::Int(2))], None),
            Err(Error::OutsideVault(_))
        ));
        assert_eq!(
            std::fs::read_to_string(outside.join("secret.md")).unwrap(),
            "---\na: 1\n---\n"
        );
        assert_eq!(std::fs::read_dir(&outside).unwrap().count(), 1);
        std::fs::remove_file(t.0.join("link")).unwrap();
        std::fs::remove_file(t.0.join("Secret.md")).unwrap();
        std::fs::remove_dir_all(&outside).unwrap();
    }
    // Hidden folders on the include list are part of the vault.
    v.create(".agents/Notes.md", "Agent notes.\n").unwrap();
    assert_eq!(
        rows(
            &v,
            "SELECT count(*) FROM documents WHERE path = '.agents/Notes.md'"
        ),
        json!([[1]])
    );
    std::fs::remove_file(t.0.join(".agents/Notes.md")).unwrap();
    // Unsupported YAML (anchors) and unparseable frontmatter: refused, untouched.
    v.create("Anchored.md", "---\nbase: &b 1\ncopy: *b\n---\n")
        .unwrap();
    let e = v
        .edit("Anchored.md", &[set("base", Value::Int(2))], None)
        .unwrap_err();
    assert!(matches!(e, Error::Edit { .. }), "{e}");
    let e = v
        .edit("Broken.md", &[set("type", Value::str("x"))], None)
        .unwrap_err();
    assert!(matches!(e, Error::Edit { .. }), "{e}");
    assert!(matches!(
        v.edit("Missing.md", &[], None),
        Err(Error::NotFound(_))
    ));
    let mut after = files(&t.0);
    after.retain(|f| f != "Anchored.md");
    assert_eq!(before, after);
}
