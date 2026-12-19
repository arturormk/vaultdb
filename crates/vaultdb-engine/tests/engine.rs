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

fn read(t: &Tmp, p: &str) -> String {
    std::fs::read_to_string(t.0.join(p)).unwrap()
}

/// Links that do not reach a file, other than the fixture's own.
fn broken(v: &Vault) -> serde_json::Value {
    rows(
        v,
        "SELECT path, target FROM links WHERE status = 'unresolved' AND target <> 'Nowhere' ORDER BY path, line",
    )
}

#[test]
fn renaming_a_note_updates_every_link_in_one_change() {
    let (t, mut v) = vault("rename");
    let m = v
        .move_path(
            "Projects/Alpha.md",
            "Projects/Alpha Prime.md",
            None,
            &vaultdb_engine::MoveOptions::default(),
        )
        .unwrap();
    assert_eq!(m.to, "Projects/Alpha Prime.md");
    assert!(!t.0.join("Projects/Alpha.md").exists());
    assert!(read(&t, "Home.md").contains("[[Projects/Alpha Prime|Alpha]]"));
    assert!(read(&t, "People/Ana.md").contains("Ana leads [[Alpha Prime]]."));
    assert!(read(&t, "Projects/Beta.md").contains("links to [[Alpha Prime]]."));
    let own = read(&t, "Projects/Alpha Prime.md");
    assert!(own.contains("[Home](../Home.md). Details in [[Alpha Prime#Risks]] and [[#Risks]]."));
    let mut paths: Vec<&str> = m.updated.iter().map(|u| u.path.as_str()).collect();
    paths.sort();
    assert_eq!(
        paths,
        [
            "Home.md",
            "People/Ana.md",
            "Projects/Alpha Prime.md",
            "Projects/Beta.md"
        ]
    );
    assert_eq!(
        m.revision,
        Some(vaultdb_core::revision(own.as_bytes())),
        "the moved note's revision"
    );
    // The index is current: nothing points at the old name, the new one is there.
    assert_eq!(broken(&v), json!([]));
    assert_eq!(
        rows(
            &v,
            "SELECT count(*) FROM links WHERE resolved = 'Projects/Alpha Prime.md'"
        ),
        json!([[5]])
    );
    // Plain mentions of the old name are reported, not changed.
    assert!(
        m.mentions
            .iter()
            .any(|x| x.path == "Projects/Alpha Prime.md" && x.text == "# Alpha"),
        "{:?}",
        m.mentions
    );
    // The display text of a rewritten link still says Alpha; the new name
    // itself does not count.
    let at: Vec<(&str, usize)> = m
        .mentions
        .iter()
        .map(|x| (x.path.as_str(), x.line))
        .collect();
    assert_eq!(at, [("Home.md", 8), ("Projects/Alpha Prime.md", 7)]);
}

/// Wikis in several folders with the same page names. As in Obsidian, a
/// bare name reaches a file at the vault root first (the fixture has a
/// `Home.md`), else the page beside the note; `./` reaches the page beside
/// it. Backlinks and renames follow.
#[test]
fn same_page_names_in_several_folders() {
    let (t, mut v) = vault("wikis");
    for w in ["Wiki1", "Wiki2"] {
        v.create(&format!("{w}/Home.md"), "# Home\n").unwrap();
        v.create(&format!("{w}/Page.md"), "# Page\n").unwrap();
        v.create(
            &format!("{w}/Other.md"),
            "[[Home]], [[./Home]], [[Page]].\n",
        )
        .unwrap();
    }
    v.create("Wiki2/Start.md", "# Start\n").unwrap();
    let links = |v: &Vault| {
        rows(
            v,
            "SELECT path, target, resolved FROM links WHERE path LIKE 'Wiki%' ORDER BY path, line, target",
        )
    };
    assert_eq!(
        links(&v),
        json!([
            ["Wiki1/Other.md", "./Home", "Wiki1/Home.md"],
            ["Wiki1/Other.md", "Home", "Home.md"],
            ["Wiki1/Other.md", "Page", "Wiki1/Page.md"],
            ["Wiki2/Other.md", "./Home", "Wiki2/Home.md"],
            ["Wiki2/Other.md", "Home", "Home.md"],
            ["Wiki2/Other.md", "Page", "Wiki2/Page.md"]
        ])
    );
    let opts = vaultdb_engine::MoveOptions::default();
    // `Start` is in Wiki2 as well, but from Wiki1 the bare name reaches Wiki1's.
    let m = v
        .move_path("Wiki1/Page.md", "Wiki1/Start.md", None, &opts)
        .unwrap();
    assert_eq!(m.updated.len(), 1, "{:?}", m.updated);
    let m = v
        .move_path("Wiki1/Home.md", "Wiki1/Main.md", None, &opts)
        .unwrap();
    assert_eq!(m.updated.len(), 1, "{:?}", m.updated);
    assert_eq!(
        read(&t, "Wiki1/Other.md"),
        "[[Home]], [[./Main]], [[Start]].\n"
    );
    assert_eq!(
        read(&t, "Wiki2/Other.md"),
        "[[Home]], [[./Home]], [[Page]].\n"
    );
    assert_eq!(
        links(&v),
        json!([
            ["Wiki1/Other.md", "./Main", "Wiki1/Main.md"],
            ["Wiki1/Other.md", "Home", "Home.md"],
            ["Wiki1/Other.md", "Start", "Wiki1/Start.md"],
            ["Wiki2/Other.md", "./Home", "Wiki2/Home.md"],
            ["Wiki2/Other.md", "Home", "Home.md"],
            ["Wiki2/Other.md", "Page", "Wiki2/Page.md"]
        ])
    );
}

#[test]
fn moving_keeps_names_that_still_work_and_fixes_relative_links() {
    let (t, mut v) = vault("move");
    let opts = vaultdb_engine::MoveOptions::default();
    let before_ana = read(&t, "People/Ana.md");
    let m = v
        .move_path("Projects/Alpha.md", "Alpha.md", None, &opts)
        .unwrap();
    assert_eq!(
        read(&t, "People/Ana.md"),
        before_ana,
        "[[Alpha]] still works"
    );
    assert!(read(&t, "Home.md").contains("[[Alpha|Alpha]]"));
    assert!(read(&t, "Alpha.md").contains("Back to [Home](Home.md)."));
    assert_eq!(m.updated.len(), 2, "{:?}", m.updated);
    // Into a folder (named with a trailing slash), and an attachment.
    v.move_path("Alpha.md", "Archive/", None, &opts).unwrap();
    // `Home.md` has no folder: it still finds Home.md by name (as in
    // Obsidian), so the link is left as it is.
    assert!(read(&t, "Archive/Alpha.md").contains("Back to [Home](Home.md)."));
    v.move_path("assets/diagram.svg", "img/diagram.svg", None, &opts)
        .unwrap();
    let home = read(&t, "Home.md");
    assert!(home.contains("[the diagram](img/diagram.svg)"), "{home}");
    assert!(home.contains("![[diagram.svg]]"));
    assert_eq!(broken(&v), json!([]));
    // Refusals change nothing.
    let e = v
        .move_path("Home.md", "People/Ana.md", None, &opts)
        .unwrap_err();
    assert!(matches!(e, Error::AlreadyExists(_)), "{e}");
    let e = v.move_path("Home.md", "Home.txt", None, &opts).unwrap_err();
    assert!(e.to_string().contains("keep the extension .md"), "{e}");
    let e = v
        .move_path("Home.md", "Start.md", Some("blake3:stale"), &opts)
        .unwrap_err();
    assert!(matches!(e, Error::Conflict { .. }), "{e}");
    let e = v
        .move_path("Home.md", ".obsidian/Home.md", None, &opts)
        .unwrap_err();
    assert!(matches!(e, Error::Protected(_)), "{e}");
    assert!(t.0.join("Home.md").exists());
}

#[test]
fn a_new_name_that_makes_other_links_ambiguous_disambiguates_them() {
    let (t, mut v) = vault("ambiguous");
    v.move_path(
        "People/Ana.md",
        "People/Beta.md",
        None,
        &vaultdb_engine::MoveOptions::default(),
    )
    .unwrap();
    let home = read(&t, "Home.md");
    assert!(home.contains("owner: \"[[People/Beta]]\""), "{home}");
    assert!(home.contains("or [[Projects/Beta]]."), "{home}");
    assert!(home.contains("- [ ] call [[People/Beta]]"), "{home}");
    assert_eq!(broken(&v), json!([]));
    assert_eq!(
        rows(
            &v,
            "SELECT count(*) FROM links WHERE status = 'ambiguous' AND target LIKE '%Beta%'"
        ),
        json!([[0]])
    );
}

#[test]
fn links_that_cannot_be_rewritten_stop_the_move_unless_allowed() {
    let (t, mut v) = vault("unfixed");
    v.create(
        "Escaped.md",
        "---\nup: \"[[Ana\\u0020]]\"\n---\nAlso [[Ana]].\n",
    )
    .unwrap();
    let before = files(&t.0);
    let home = read(&t, "Home.md");
    let opts = vaultdb_engine::MoveOptions::default();
    let e = v
        .move_path("People/Ana.md", "People/Ana B.md", None, &opts)
        .unwrap_err();
    let msg = e.to_string();
    assert!(matches!(e, Error::LinksNotUpdated { .. }), "{msg}");
    assert!(msg.contains("Escaped.md line 2"), "{msg}");
    assert!(msg.contains("allow_unfixed_links"), "{msg}");
    assert_eq!(files(&t.0), before);
    assert_eq!(read(&t, "Home.md"), home);
    let m = v
        .move_path(
            "People/Ana.md",
            "People/Ana B.md",
            None,
            &vaultdb_engine::MoveOptions {
                allow_unfixed_links: true,
                ..opts
            },
        )
        .unwrap();
    assert_eq!(m.unfixed.len(), 1);
    assert_eq!(
        read(&t, "Escaped.md"),
        "---\nup: \"[[Ana\\u0020]]\"\n---\nAlso [[Ana B]].\n"
    );
}

#[test]
fn deletes_go_to_the_trash_and_report_links_left_behind() {
    let (t, mut v) = vault("delete");
    let d = v.delete_path("Projects/Beta.md", None, false).unwrap();
    assert_eq!(d.trash.as_deref(), Some(".trash/Projects/Beta.md"));
    assert_eq!(d.linked_from, ["Home.md"]);
    assert!(t.0.join(".trash/Projects/Beta.md").exists());
    assert_eq!(
        broken(&v),
        json!([["Home.md", "Beta"]]),
        "the link is left, now unresolved"
    );
    v.create("Projects/Beta.md", "again\n").unwrap();
    let d = v.delete_path("Projects/Beta.md", None, false).unwrap();
    assert_eq!(d.trash.as_deref(), Some(".trash/Projects/Beta 1.md"));
    v.create("Projects/Beta.md", "third\n").unwrap();
    let e = v
        .delete_path("Projects/Beta.md", Some("blake3:stale"), true)
        .unwrap_err();
    assert!(matches!(e, Error::Conflict { .. }), "{e}");
    let d = v.delete_path("Projects/Beta.md", None, true).unwrap();
    assert_eq!(d.trash, None);
    assert!(!t.0.join("Projects/Beta.md").exists());
    assert!(matches!(
        v.delete_path("Projects/Beta.md", None, true).unwrap_err(),
        Error::NotFound(_)
    ));
}

/// A note deleted for good leaves no readable copy of its text in the index
/// files: not in freed pages (secure_delete), not in the full-text segments,
/// not in older pages the log still holds.
#[test]
fn text_deleted_for_good_is_gone_from_the_index_files() {
    let (t, mut v) = vault("secure-delete");
    let secret = "Zorblaxian quintessence";
    // As the full-text index stores it (lowercased, stemmed).
    let term = "zorblax";
    let text = format!("---\ncode: {secret} prop\n---\n# {secret} heading\n\n{secret} body.\n");
    v.create("Secret.md", &text).unwrap();
    // Several later writes, so the log holds several copies of the pages.
    for i in 0..3 {
        v.create(&format!("Other {i}.md"), "filler\n").unwrap();
    }
    let index = t.0.join(".vaultdb/index.sqlite");
    let found = || -> Vec<String> {
        ["", "-wal"]
            .iter()
            .filter(|sfx| {
                let bytes = std::fs::read(format!("{}{sfx}", index.display())).unwrap_or_default();
                [secret, term]
                    .iter()
                    .any(|s| bytes.windows(s.len()).any(|w| w == s.as_bytes()))
            })
            .map(|s| s.to_string())
            .collect()
    };
    assert!(!found().is_empty(), "the test must see the text before");
    assert_eq!(
        rows(
            &v,
            "SELECT count(*) FROM fts_vocab WHERE term = 'zorblaxian'"
        ),
        json!([[1]])
    );

    let d = v.delete_path("Secret.md", None, true).unwrap();
    assert_eq!(d.index_warning, None);
    assert_eq!(found(), Vec::<String>::new(), "text left in index files");
    assert_eq!(
        rows(
            &v,
            "SELECT count(*) FROM fts_vocab WHERE term = 'zorblaxian'"
        ),
        json!([[0]])
    );
    let wal = std::fs::metadata(format!("{}-wal", index.display())).map_or(0, |m| m.len());
    assert_eq!(wal, 0, "the log is emptied");
}

#[test]
fn folders_move_and_rename_with_everything_in_them() {
    let (t, mut v) = vault("folders");
    let opts = vaultdb_engine::MoveOptions::default();
    std::fs::create_dir_all(t.0.join("Projects/.cache")).unwrap();
    std::fs::write(t.0.join("Projects/.cache/x.bin"), "x").unwrap();
    let home = read(&t, "Home.md");
    // Into another folder: links written as a path suffix still resolve; the
    // moved notes' relative links get one more `../`.
    // A folder's target is its own new path, a trailing `/` or not.
    let m = v
        .move_path("Projects", "Work/Projects/", None, &opts)
        .unwrap();
    assert_eq!(m.to, "Work/Projects");
    assert_eq!(m.revision, None);
    assert_eq!(m.files, 4, "three notes and the conflict copy");
    assert_eq!(
        read(&t, "Home.md"),
        home,
        "[[Projects/Alpha]] still finds it"
    );
    assert!(read(&t, "Work/Projects/Alpha.md").contains("Back to [Home](../../Home.md)."));
    assert!(
        t.0.join("Work/Projects/.cache/x.bin").exists(),
        "unindexed files move too"
    );
    assert!(!t.0.join("Projects").exists());
    assert_eq!(broken(&v), json!([]));
    // Renamed: `[[Projects/Alpha]]` no longer resolves, and it was not the
    // full path, so it gets the shortest form; a full path stays full.
    v.create("Index.md", "[[Work/Projects/Beta]]\n").unwrap();
    v.move_path("Work/Projects", "Work/Active", None, &opts)
        .unwrap();
    assert!(read(&t, "Home.md").contains("[[Alpha|Alpha]]"));
    assert_eq!(read(&t, "Index.md"), "[[Work/Active/Beta]]\n");
    assert_eq!(broken(&v), json!([]));
    // Refusals.
    for (from, to) in [
        ("Work", "Work/Active/Inner"),
        ("Work", "Home.md"),
        ("Work", ".obsidian/x"),
    ] {
        assert!(
            v.move_path(from, to, None, &opts).is_err(),
            "{from} -> {to}"
        );
    }
    // An existing folder: taken over if empty, refused with advice if not.
    std::fs::create_dir_all(t.0.join("Empty")).unwrap();
    v.move_path("Work/Active", "Empty", None, &opts).unwrap();
    assert!(t.0.join("Empty/Alpha.md").exists());
    let e = v.move_path("Empty", "People", None, &opts).unwrap_err();
    assert!(e.to_string().contains("\"People/Empty\""), "{e}");
    v.move_path("Empty", "Work/Active", None, &opts).unwrap();
    let e = v
        .move_path("Work", "Elsewhere", Some("blake3:x"), &opts)
        .unwrap_err();
    assert!(e.to_string().contains("folders have no revision"), "{e}");
    assert!(t.0.join("Work/Active/Alpha.md").exists());
}

#[test]
fn folders_are_deleted_into_the_trash_only() {
    let (t, mut v) = vault("folder-delete");
    let e = v.delete_path("People", None, true).unwrap_err();
    assert!(matches!(e, Error::Refused(_)), "{e}");
    let d = v.delete_path("People/", None, false).unwrap();
    assert_eq!(d.trash.as_deref(), Some(".trash/People"));
    assert_eq!(d.linked_from, ["Home.md"]);
    assert!(t.0.join(".trash/People/Ana.md").exists());
    assert_eq!(
        rows(&v, "SELECT count(*) FROM files WHERE path LIKE 'People/%'"),
        json!([[0]])
    );
    std::fs::create_dir_all(t.0.join("People")).unwrap();
    std::fs::write(t.0.join("People/Ben.md"), "Ben\n").unwrap();
    let d = v.delete_path("People", None, false).unwrap();
    assert_eq!(d.trash.as_deref(), Some(".trash/People 1"));
}

const PNG: &[u8] =
    b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x03\x08\x06\0\0\0\x1f\x15\xc4\x89";
const PDF: &[u8] = b"%PDF-1.4\n%test\n";

fn rev_of(v: &Vault, p: &str) -> String {
    v.read(p).unwrap().revision
}

#[test]
fn attachments_go_exactly_where_asked_and_embed_in_one_change() {
    use vaultdb_engine::Embed;
    let (t, mut v) = vault("attach");
    // Exactly the path given; missing folders are made.
    let a = v.attach("Media/2026/a/pic.png", PNG, None).unwrap();
    assert_eq!(a.path, "Media/2026/a/pic.png");
    assert_eq!(a.mime.as_deref(), Some("image/png"));
    assert_eq!(
        std::fs::read(t.0.join("Media/2026/a/pic.png")).unwrap(),
        PNG
    );
    // Never over anything, never renamed.
    let e = v.attach("Media/2026/a/pic.png", PNG, None).unwrap_err();
    assert!(matches!(e, Error::AlreadyExists(_)), "{e}");
    // Refused: wrong type, a note, no extension, hidden or reserved places.
    for (p, bytes, want) in [
        ("x/pic.pdf", PNG, "name it .png"),
        ("x/doc.pdf", &b"plain"[..], "not a .pdf file"),
        ("x/note.md", PDF, "create_note"),
        ("x/noext", PDF, "no extension"),
        (".obsidian/pic.png", PNG, ""),
        (".vaultdb/pic.png", PNG, ""),
        ("../out.png", PNG, ""),
    ] {
        let e = v.attach(p, bytes, None).unwrap_err().to_string();
        assert!(e.contains(want), "{p}: {e}");
        assert!(!t.0.join(p).exists(), "{p}");
    }

    // With an embed: the shortest name that reaches it alone, at the end of
    // the section asked for, in the same change.
    let home = rev_of(&v, "Home.md");
    let a = v
        .attach(
            "Media/2026/b/pic.png",
            PNG,
            Some(&Embed {
                note: "Home.md".into(),
                expected: home.clone(),
                heading: Some("Home".into()),
            }),
        )
        .unwrap();
    let (note, nrev, line) = a.embedded.unwrap();
    assert_eq!(
        (note.as_str(), nrev.clone()),
        ("Home.md", rev_of(&v, "Home.md"))
    );
    let text = std::fs::read_to_string(t.0.join("Home.md")).unwrap();
    assert_eq!(text.lines().nth(line - 1), Some("![[b/pic.png]]"), "{text}");
    assert!(text.find("![[b/pic.png]]").unwrap() < text.find("## Today").unwrap());
    let r = v
        .query(
            "SELECT resolved FROM links WHERE path = 'Home.md' AND target = 'b/pic.png'",
            10,
        )
        .unwrap();
    assert_eq!(r.rows, vec![vec![json!("Media/2026/b/pic.png")]]);

    let p = v
        .attach(
            "Docs/only.pdf",
            PDF,
            Some(&Embed {
                note: "Home.md".into(),
                expected: nrev.clone(),
                heading: None,
            }),
        )
        .unwrap();
    let text = std::fs::read_to_string(t.0.join("Home.md")).unwrap();
    assert!(text.trim_end().ends_with("![[only.pdf]]"), "{text}");
    let nrev = p.embedded.unwrap().1;

    // A stale note revision changes nothing: no file either.
    let e = v
        .attach(
            "Docs/late.pdf",
            PDF,
            Some(&Embed {
                note: "Home.md".into(),
                expected: home,
                heading: None,
            }),
        )
        .unwrap_err();
    assert!(matches!(e, Error::Conflict { .. }), "{e}");
    assert!(!t.0.join("Docs/late.pdf").exists());
    assert_eq!(rev_of(&v, "Home.md"), nrev);

    // A missing heading changes nothing either.
    let e = v
        .attach(
            "Docs/late.pdf",
            PDF,
            Some(&Embed {
                note: "Home.md".into(),
                expected: nrev,
                heading: Some("Nope".into()),
            }),
        )
        .unwrap_err();
    assert!(e.to_string().contains("Nope"), "{e}");
    assert!(!t.0.join("Docs/late.pdf").exists());
}

#[test]
fn attachments_are_replaced_at_a_known_revision_keeping_the_old_one() {
    let (t, mut v) = vault("replace-file");
    let png2: Vec<u8> = [PNG, b"more"].concat();
    let home = rev_of(&v, "Home.md");
    let a = v
        .attach(
            "img/pic.png",
            PNG,
            Some(&vaultdb_engine::Embed {
                note: "Home.md".into(),
                expected: home,
                heading: None,
            }),
        )
        .unwrap();

    let info = v.file_info("img/pic.png").unwrap();
    assert_eq!(info.revision, a.revision);
    assert_eq!(info.dimensions, Some((2, 3)));
    assert_eq!(info.linked_from, vec!["Home.md"]);

    // Wrong revision, other type, a note, same bytes: refused, nothing changed.
    let e = v
        .replace_file("img/pic.png", &png2, "blake3:x")
        .unwrap_err();
    assert!(matches!(e, Error::Conflict { .. }), "{e}");
    let e = v.replace_file("img/pic.png", PDF, &a.revision).unwrap_err();
    assert!(e.to_string().contains("name it .pdf"), "{e}");
    let e = v.replace_file("img/pic.png", PNG, &a.revision).unwrap_err();
    assert!(e.to_string().contains("already has exactly"), "{e}");
    let e = v.replace_file("Home.md", PDF, "blake3:x").unwrap_err();
    assert!(e.to_string().contains("note"), "{e}");
    assert!(!t.0.join(".trash").exists());

    let r = v.replace_file("img/pic.png", &png2, &a.revision).unwrap();
    assert_eq!(std::fs::read(t.0.join("img/pic.png")).unwrap(), png2);
    assert_eq!(r.previous_kept, ".trash/img/pic.png");
    assert_eq!(std::fs::read(t.0.join(".trash/img/pic.png")).unwrap(), PNG);
    assert_eq!(r.linked_from, vec!["Home.md"]);
    assert_eq!(r.revision, rev_of_file(&t.0.join("img/pic.png")));
    // A second replace keeps both earlier versions.
    let r2 = v.replace_file("img/pic.png", PNG, &r.revision).unwrap();
    assert_eq!(r2.previous_kept, ".trash/img/pic 1.png");

    // Moving and deleting attachments: links follow, deletes go to the trash.
    let m = v
        .move_path("img/pic.png", "Media/photo.png", None, &Default::default())
        .unwrap();
    assert_eq!(m.updated.len(), 1);
    assert!(
        std::fs::read_to_string(t.0.join("Home.md"))
            .unwrap()
            .contains("![[photo.png]]")
    );
    let d = v
        .delete_path("Media/photo.png", Some(&r2.revision), false)
        .unwrap();
    assert_eq!(d.trash.as_deref(), Some(".trash/Media/photo.png"));
    assert_eq!(d.linked_from, vec!["Home.md"]);
}

fn rev_of_file(p: &Path) -> String {
    vaultdb_write::fsx::read_rev(p).unwrap().unwrap().1
}

/// Several changes as one transaction: every step, or none.
#[test]
fn batches_apply_every_step_or_none() {
    use vaultdb_engine::Step;
    let (t, mut v) = vault("batch");
    let alpha = rev_of(&v, "Projects/Alpha.md");
    let beta = rev_of(&v, "Projects/Beta.md");
    let ana = rev_of(&v, "People/Ana.md");
    let before = files(&t.0);
    let props = |path: &str, expected: Option<&str>, ops: Vec<Op>| Step::Properties {
        path: path.into(),
        expected: expected.map(String::from),
        ops,
    };

    // A step that cannot be made (the last one) leaves everything as it was.
    let steps = vec![
        props(
            "Projects/Alpha.md",
            Some(&alpha),
            vec![set("status", Value::Str("done".into()))],
        ),
        Step::Create {
            path: "Projects/Delta.md".into(),
            content: "# Delta\n".into(),
        },
        Step::Body {
            path: "People/Ana.md".into(),
            expected: Some(ana.clone()),
            edits: vec![BodyEdit::SetTask {
                text: Some("no such task".into()),
                line: None,
                done: true,
            }],
        },
    ];
    let e = v.batch(&steps).unwrap_err();
    assert!(matches!(&e, Error::Step { index: 2, .. }), "{e}");
    assert!(e.to_string().contains("step 3 (\"People/Ana.md\")"), "{e}");
    assert_eq!(files(&t.0), before);
    assert_eq!(rev_of(&v, "Projects/Alpha.md"), alpha);

    // A stale revision anywhere: a conflict naming the step, nothing written.
    let mut stale = steps.clone();
    stale[2] = props(
        "Projects/Beta.md",
        Some(&alpha),
        vec![set("x", Value::Str("1".into()))],
    );
    let e = v.batch(&stale).unwrap_err();
    match &e {
        Error::Step {
            index: 2, source, ..
        } => assert!(matches!(**source, Error::Conflict { .. })),
        _ => panic!("{e}"),
    }
    assert_eq!(files(&t.0), before);

    // All steps: in order, each seeing what the earlier ones did.
    let steps = vec![
        props(
            "Projects/Alpha.md",
            Some(&alpha),
            vec![set("status", Value::Str("done".into()))],
        ),
        // Later steps on the same note need no revision (or the same one).
        props(
            "Projects/Alpha.md",
            None,
            vec![set("owner", Value::Str("Ana".into()))],
        ),
        Step::Body {
            path: "Projects/Alpha.md".into(),
            expected: Some(alpha.clone()),
            edits: vec![BodyEdit::Append {
                target: Some(Target {
                    heading: Some("Risks".into()),
                    line: None,
                }),
                text: "- [ ] closed by the batch".into(),
            }],
        },
        Step::Create {
            path: "Projects/New/Delta.md".into(),
            content: "# Delta\n".into(),
        },
        props(
            "Projects/New/Delta.md",
            None,
            vec![set("type", Value::Str("project".into()))],
        ),
        Step::Delete {
            path: "Projects/Beta.md".into(),
            expected: Some(beta.clone()),
            permanent: false,
        },
        Step::Replace {
            path: "People/Ana.md".into(),
            expected: Some(ana.clone()),
            content: "Ana.\n".into(),
        },
        // Already so: no change.
        props(
            "Projects/Alpha.md",
            None,
            vec![set("status", Value::Str("done".into()))],
        ),
    ];
    let b = v.batch(&steps).unwrap();
    assert!(b.changed);
    let changed: Vec<bool> = b.steps.iter().map(|s| s.changed).collect();
    assert_eq!(changed, [true, true, true, true, true, true, true, false]);
    assert!(b.steps[2].body.is_some());
    let paths: Vec<&str> = b.files.iter().map(|f| f.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "Projects/Alpha.md",
            "Projects/New/Delta.md",
            "Projects/Beta.md",
            "People/Ana.md"
        ]
    );
    let doc = v.read("Projects/Alpha.md").unwrap();
    assert_eq!(doc.props["status"], "done");
    assert_eq!(doc.props["owner"], "Ana");
    assert!(
        doc.content
            .contains("- [ ] budget review #finance\n- [ ] closed by the batch")
    );
    assert_eq!(b.files[0].revision.as_deref(), Some(doc.revision.as_str()));
    assert_eq!(b.files[0].previous.as_deref(), Some(alpha.as_str()));
    assert_eq!(
        read(&t, "Projects/New/Delta.md"),
        "---\ntype: project\n---\n# Delta\n"
    );
    assert_eq!(b.files[1].previous, None);
    assert_eq!(b.files[2].revision, None);
    assert_eq!(b.files[2].trash.as_deref(), Some(".trash/Projects/Beta.md"));
    assert!(t.0.join(".trash/Projects/Beta.md").exists());
    assert!(!t.0.join("Projects/Beta.md").exists());
    assert_eq!(read(&t, "People/Ana.md"), "Ana.\n");
    // The index has it all at once.
    assert_eq!(
        rows(
            &v,
            "SELECT path FROM documents WHERE owner = 'Ana' OR path LIKE 'Projects/New/%' ORDER BY path"
        ),
        json!([["Projects/Alpha.md"], ["Projects/New/Delta.md"]])
    );

    // Nothing to change: nothing written.
    let now = rev_of(&v, "Projects/Alpha.md");
    let b = v
        .batch(&[props(
            "Projects/Alpha.md",
            Some(&now),
            vec![set("status", Value::Str("done".into()))],
        )])
        .unwrap();
    assert!(!b.changed);
    assert_eq!(b.files[0].revision.as_deref(), Some(now.as_str()));

    // Refused, with the step named.
    let delta = rev_of(&v, "Projects/New/Delta.md");
    let refused: Vec<(Vec<Step>, &str)> = vec![
        (vec![], "at least one step"),
        (
            vec![props(
                "Projects/Alpha.md",
                None,
                vec![set("a", Value::Str("b".into()))],
            )],
            "needs expected_revision",
        ),
        (
            vec![
                props(
                    "Projects/Alpha.md",
                    Some(&now),
                    vec![set("a", Value::Str("b".into()))],
                ),
                props(
                    "Projects/Alpha.md",
                    Some(&delta),
                    vec![set("a", Value::Str("c".into()))],
                ),
            ],
            "step 2",
        ),
        (
            vec![Step::Create {
                path: "Projects/Alpha.md".into(),
                content: String::new(),
            }],
            "already exists",
        ),
        (
            vec![
                Step::Delete {
                    path: "Projects/Alpha.md".into(),
                    expected: None,
                    permanent: true,
                },
                props(
                    "Projects/Alpha.md",
                    None,
                    vec![set("a", Value::Str("b".into()))],
                ),
            ],
            "deleted by an earlier step",
        ),
        (
            vec![
                Step::Delete {
                    path: "Projects/Alpha.md".into(),
                    expected: None,
                    permanent: true,
                },
                Step::Create {
                    path: "Projects/Alpha.md".into(),
                    content: String::new(),
                },
            ],
            "cannot create a note where it deletes one",
        ),
        (
            vec![Step::Delete {
                path: "Projects".into(),
                expected: None,
                permanent: false,
            }],
            "is a folder",
        ),
        (
            vec![Step::Delete {
                path: "Nope.md".into(),
                expected: None,
                permanent: false,
            }],
            "no such file",
        ),
        (
            vec![Step::Create {
                path: ".vaultdb/x.md".into(),
                content: String::new(),
            }],
            "not part of the vault",
        ),
        (
            vec![props("assets/diagram.svg", Some(&now), vec![])],
            "invalid path",
        ),
    ];
    let before = files(&t.0);
    for (steps, why) in refused {
        let e = v.batch(&steps).unwrap_err().to_string();
        assert!(e.contains(why), "{why}: {e}");
    }
    assert_eq!(files(&t.0), before);

    // Deleting an attachment for good (hashed as a stream, never read whole).
    let svg = rev_of_file(&t.0.join("assets/diagram.svg"));
    let b = v
        .batch(&[Step::Delete {
            path: "assets/diagram.svg".into(),
            expected: Some(svg),
            permanent: true,
        }])
        .unwrap();
    assert_eq!(b.files[0].trash, None);
    assert!(!t.0.join("assets/diagram.svg").exists());
}
