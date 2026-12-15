//! The index against committed fixture vaults, copied to a temporary folder
//! (an index is never written into the fixtures).

use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};
use vaultdb_index::{Index, Match, Options, Params};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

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

struct Vault(PathBuf);

impl Vault {
    fn new(fixture_name: &str, test: &str) -> Vault {
        let dir = std::env::temp_dir().join(format!("vaultdb-index-{test}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        copy_dir(&fixture(fixture_name), &dir);
        Vault(dir)
    }
    fn open(&self) -> Index {
        Index::open(&self.0, Options::default()).unwrap()
    }
    fn write(&self, rel: &str, text: &str) {
        let p = self.0.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, text).unwrap();
    }
}

impl Drop for Vault {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Rows of a query as JSON arrays.
fn q(ix: &Index, sql: &str) -> Vec<Json> {
    ix.query(sql, 1000)
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .rows
        .into_iter()
        .map(Json::from)
        .collect()
}

#[test]
fn files_documents_and_exclusions() {
    let v = Vault::new("links-vault", "files");
    let mut ix = v.open();
    assert!(ix.rebuilt);
    let r = ix.sync(false).unwrap();
    // .obsidian/ is skipped; .agents/ is not; the index's own files are not listed.
    assert_eq!((r.files, r.documents, r.added), (11, 9, 11), "{r:?}");
    assert!(r.errors.is_empty());
    let paths = q(
        &ix,
        "SELECT path FROM files WHERE path LIKE '.%' ORDER BY path",
    );
    assert_eq!(paths, [json!([".agents/AGENTS.md"])]);
    // Conflict copies are files, not documents.
    assert_eq!(
        q(&ix, "SELECT path, original FROM conflicts"),
        [json!([
            "Projects/Alpha.conflict.20261213T192501Z.md",
            "Projects/Alpha.md"
        ])]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT count(*) FROM documents WHERE path LIKE '%conflict%'"
        ),
        [json!([0])]
    );
    // Broken frontmatter: still a document, with the error and its body.
    let broken = q(
        &ix,
        "SELECT frontmatter, frontmatter_error IS NOT NULL, properties FROM documents WHERE path = 'Broken.md'",
    );
    assert_eq!(broken, [json!(["error", 1, {}])]);
    assert_eq!(
        q(&ix, "SELECT line FROM tags WHERE tag = 'broken'"),
        [json!([4])]
    );
    // Revisions are blake3 of the bytes.
    let rev = q(
        &ix,
        "SELECT revision FROM documents WHERE path = 'Projects/Plan.md'",
    );
    assert_eq!(
        rev,
        [json!([format!(
            "blake3:{}",
            blake3_hex(b"Plan for projects.\n")
        )])]
    );
}

fn blake3_hex(b: &[u8]) -> String {
    blake3::hash(b).to_hex().to_string()
}

#[test]
fn properties_are_queryable_with_late_typing() {
    let v = Vault::new("links-vault", "props");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    // `budget: 1200` and `budget: "950"` are both numbers when compared to one.
    assert_eq!(
        q(
            &ix,
            "SELECT basename, budget FROM documents WHERE type = 'project' AND budget > 1000"
        ),
        [json!(["Alpha", "1200"])]
    );
    assert_eq!(
        q(&ix, "SELECT basename FROM documents WHERE budget < 1000"),
        [json!(["Beta"])]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT basename FROM documents WHERE contains(role, 'reviewer')"
        ),
        [json!(["Ana"])]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT key, idx, value FROM properties WHERE path = 'People/Ana.md' AND key = 'role' ORDER BY idx"
        ),
        [
            json!(["role", null, "[\"lead\",\"reviewer\"]"]),
            json!(["role", 0, "lead"]),
            json!(["role", 1, "reviewer"])
        ]
    );
    // properties comes back as JSON, not as a JSONB blob.
    assert_eq!(
        q(
            &ix,
            "SELECT properties FROM documents WHERE path = 'Projects/Beta.md'"
        ),
        [json!([{"type": "project", "status": "paused", "budget": "950"}])]
    );
    // The `properties` column of documents and the `properties` relation
    // live side by side, in one query too.
    assert_eq!(
        q(
            &ix,
            "SELECT p.value, properties ->> '$.budget', d.properties ->> '$.type' \
             FROM documents d JOIN properties p ON p.path = d.path \
             WHERE d.path = 'Projects/Beta.md' AND p.key = 'status'"
        ),
        [json!(["paused", "950", "project"])]
    );
    // Columns are named after what was written.
    let r = ix
        .query(
            "SELECT basename, status FROM documents WHERE status IS NOT NULL ORDER BY 1",
            10,
        )
        .unwrap();
    assert_eq!(r.columns, ["basename", "status"]);
}

#[test]
fn links_resolve_against_the_vault() {
    let v = Vault::new("links-vault", "links");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let home = q(
        &ix,
        "SELECT line, kind, embed, target, display, resolved, status FROM links WHERE path = 'Home.md' ORDER BY line, kind, target",
    );
    assert_eq!(
        home,
        [
            json!([4, "property", 0, "Ana", null, "People/Ana.md", "resolved"]),
            json!([
                8,
                "wikilink",
                0,
                "Beta",
                null,
                "Projects/Beta.md",
                "resolved"
            ]),
            json!([8, "wikilink", 0, "Plan", null, null, "ambiguous"]),
            json!([
                8,
                "wikilink",
                0,
                "Projects/Alpha",
                "Alpha",
                "Projects/Alpha.md",
                "resolved"
            ]),
            json!([
                9,
                "markdown",
                0,
                "assets/diagram.svg",
                "the diagram",
                "assets/diagram.svg",
                "resolved"
            ]),
            json!([
                9,
                "markdown",
                0,
                "https://example.com",
                null,
                null,
                "external"
            ]),
            json!([9, "wikilink", 0, "Nowhere", null, null, "unresolved"]),
            json!([
                11,
                "wikilink",
                1,
                "diagram.svg",
                null,
                "assets/diagram.svg",
                "resolved"
            ]),
            json!([17, "wikilink", 0, "Ana", null, "People/Ana.md", "resolved"]),
        ]
    );
    // Relative Markdown links and links to the note itself.
    assert_eq!(
        q(
            &ix,
            "SELECT target, subpath, resolved FROM links WHERE path = 'Projects/Alpha.md' ORDER BY line, target"
        ),
        [
            json!(["", "Risks", "Projects/Alpha.md"]),
            json!(["../Home.md", null, "Home.md"]),
            json!(["Alpha", "Risks", "Projects/Alpha.md"]),
        ]
    );
    // Backlinks are a plain query.
    assert_eq!(
        q(
            &ix,
            "SELECT DISTINCT path FROM links WHERE resolved = 'Projects/Alpha.md' AND path <> resolved ORDER BY path"
        ),
        [
            json!(["Home.md"]),
            json!(["People/Ana.md"]),
            json!(["Projects/Beta.md"])
        ]
    );
}

#[test]
fn tags_tasks_and_sections() {
    let v = Vault::new("links-vault", "struct");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    assert_eq!(
        q(
            &ix,
            "SELECT tag, source, line FROM tags WHERE path = 'Home.md' ORDER BY line, tag"
        ),
        [
            json!(["index", "frontmatter", 3]),
            json!(["start", "frontmatter", 3]),
            json!(["home", "inline", 13])
        ]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT path, line, done, text FROM tasks WHERE NOT done ORDER BY path"
        ),
        [
            json!(["Home.md", 17, 0, "call [[Ana]]"]),
            json!(["Projects/Alpha.md", 13, 0, "budget review #finance"])
        ]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT heading, level, line_start, line_end FROM sections WHERE path = 'Home.md'"
        ),
        [json!(["Home", 1, 6, 14]), json!(["Today", 2, 15, 18])]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT heading, level, line_start, line_end FROM sections WHERE path = 'Projects/Beta.md'"
        ),
        [json!(["", 0, 6, 6])]
    );
}

#[test]
fn incremental_sync() {
    let v = Vault::new("links-vault", "sync");
    let mut ix = v.open();
    ix.sync(false).unwrap();

    // Nothing changed: nothing is read.
    let r = ix.sync(false).unwrap();
    assert_eq!((r.added, r.updated, r.removed, r.touched), (0, 0, 0, 0));

    // Same bytes, new mtime: only the metadata changes.
    let plan = v.0.join("Projects/Plan.md");
    let t = std::fs::File::options().write(true).open(&plan).unwrap();
    t.set_modified(std::time::SystemTime::now() + std::time::Duration::from_secs(5))
        .unwrap();
    drop(t);
    let r = ix.sync(false).unwrap();
    assert_eq!((r.updated, r.touched), (0, 1));

    // Creating the missing note resolves links to it elsewhere; renaming one
    // Plan removes the ambiguity.
    v.write("Nowhere.md", "Now somewhere.\n");
    std::fs::rename(v.0.join("Archive/Plan.md"), v.0.join("Archive/Old plan.md")).unwrap();
    let r = ix.sync(false).unwrap();
    assert_eq!((r.added, r.removed), (2, 1), "{r:?}");
    assert_eq!(
        q(
            &ix,
            "SELECT target, resolved, status FROM links WHERE path = 'Home.md' AND target IN ('Nowhere', 'Plan') ORDER BY target"
        ),
        [
            json!(["Nowhere", "Nowhere.md", "resolved"]),
            json!(["Plan", "Projects/Plan.md", "resolved"])
        ]
    );

    // An edited note is re-parsed.
    v.write(
        "Projects/Beta.md",
        "---\ntype: project\nstatus: done\n---\n# Beta\nNo links now.\n",
    );
    let r = ix.sync(false).unwrap();
    assert_eq!(r.updated, 1);
    assert_eq!(
        q(&ix, "SELECT status FROM documents WHERE basename = 'Beta'"),
        [json!(["done"])]
    );
    assert_eq!(
        q(
            &ix,
            "SELECT count(*) FROM links WHERE path = 'Projects/Beta.md'"
        ),
        [json!([0])]
    );

    // Deleted notes leave no rows behind, in any relation or in search.
    std::fs::remove_file(v.0.join("People/Ana.md")).unwrap();
    let r = ix.sync(false).unwrap();
    assert_eq!(r.removed, 1);
    for rel in [
        "documents",
        "properties",
        "links",
        "sections",
        "tags",
        "tasks",
    ] {
        assert_eq!(
            q(
                &ix,
                &format!("SELECT count(*) FROM {rel} WHERE path = 'People/Ana.md'")
            ),
            [json!([0])],
            "{rel}"
        );
    }
    assert!(
        ix.search("leads", None, 10, Match::All)
            .unwrap()
            .hits
            .is_empty()
    );
    assert_eq!(
        q(
            &ix,
            "SELECT DISTINCT status FROM links WHERE path = 'Home.md' AND target = 'Ana'"
        ),
        [json!(["unresolved"])]
    );

    // A fresh index agrees with the incrementally maintained one.
    let dump = |ix: &Index| {
        let mut out = Vec::new();
        for rel in [
            "documents",
            "properties",
            "links",
            "sections",
            "tags",
            "tasks",
            "files",
        ] {
            let cols = vaultdb_index::sql::RELATIONS
                .iter()
                .find(|r| r.0 == rel)
                .unwrap()
                .1
                .join(", ");
            out.push(q(ix, &format!("SELECT {cols} FROM {rel} ORDER BY {cols}")));
        }
        out
    };
    let before = dump(&ix);
    drop(ix);
    std::fs::remove_dir_all(v.0.join(".vaultdb")).unwrap();
    let mut fresh = v.open();
    fresh.sync(false).unwrap();
    assert_eq!(before, dump(&fresh));
}

#[test]
fn stale_index_is_rebuilt() {
    let v = Vault::new("links-vault", "stale");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    drop(ix);
    let ix = v.open();
    assert!(!ix.rebuilt);
    drop(ix);
    // A different schema version on disk: the index is thrown away.
    let db = rusqlite_open(&v.0.join(".vaultdb/index.sqlite"));
    db.execute("UPDATE meta SET value = '0' WHERE key = 'schema'", [])
        .unwrap();
    drop(db);
    let mut ix = v.open();
    assert!(ix.rebuilt);
    assert_eq!(ix.sync(false).unwrap().added, 11);
}

/// Processes that open a vault with no index at the same moment (a server
/// starting while the CLI queries) must all end up on one index file: none
/// fails half-way through creating it, and none deletes the file another is
/// already using.
#[test]
fn concurrent_opens_share_one_index() {
    let v = Vault::new("links-vault", "concurrent");
    for _round in 0..20 {
        let _ = std::fs::remove_dir_all(v.0.join(".vaultdb"));
        let start = std::sync::Barrier::new(8);
        let mut ixs: Vec<Index> = std::thread::scope(|s| {
            let handles: Vec<_> = (0..8)
                .map(|_| {
                    s.spawn(|| {
                        start.wait();
                        Index::open(&v.0, Options::default())
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap().unwrap_or_else(|e| panic!("open: {e}")))
                .collect()
        });
        assert_eq!(ixs.iter().filter(|ix| ix.rebuilt).count(), 1);
        ixs[0].sync(false).unwrap();
        for ix in &ixs {
            assert_eq!(q(ix, "SELECT count(*) FROM files"), vec![json!([11])]);
        }
    }
}

fn rusqlite_open(p: &Path) -> rusqlite::Connection {
    rusqlite::Connection::open(p).unwrap()
}

#[test]
fn queries_are_read_only() {
    let v = Vault::new("links-vault", "ro");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    for sql in [
        "DELETE FROM documents",
        "DROP TABLE files_t",
        "SELECT 1; DELETE FROM files_t",
        "WITH x AS (SELECT 1) DELETE FROM files_t",
    ] {
        assert!(ix.query(sql, 10).is_err(), "{sql}");
    }
    assert_eq!(q(&ix, "SELECT count(*) FROM files"), [json!([11])]);
    let r = ix.query("SELECT path FROM files ORDER BY path", 3).unwrap();
    assert!(r.truncated && r.rows.len() == 3);
}

#[test]
fn judged_search_queries() {
    let v = Vault::new("search-vault", "search");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let tsv = std::fs::read_to_string(
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tools/fts-lab/queries/fixtures.tsv"),
    )
    .unwrap();
    let mut checked = 0;
    let mut failures = Vec::new();
    for line in tsv
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
    {
        let f: Vec<&str> = line.split('\t').collect();
        let (cat, query, expected) = (f[0], f[1], f[2]);
        // Fuzzy matching is not in the core yet.
        if cat == "typo" {
            continue;
        }
        // The lab filtered with raw SQL; the core takes VaultDB SQL.
        let filter = f.get(3).map(|_| "contains(topics, 'Humor')");
        let top: Vec<String> = ix
            .search(query, filter, 10, Match::All)
            .unwrap()
            .hits
            .into_iter()
            .map(|h| h.path)
            .collect();
        for x in expected.split('|') {
            let ok = match x.strip_prefix('!') {
                Some(neg) => !top.iter().any(|p| p.contains(neg)),
                None => top.iter().any(|p| p.contains(x)),
            };
            if !ok {
                failures.push(format!("{cat} {query:?}: {x} not satisfied by {top:?}"));
            }
        }
        checked += 1;
    }
    assert_eq!(checked, 22);
    assert!(failures.is_empty(), "{failures:#?}");
}

#[test]
fn search_locates_sections() {
    let v = Vault::new("search-vault", "sections");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let hits = ix.search("photon", None, 5, Match::All).unwrap().hits;
    let h = &hits[0];
    assert!(h.path.ends_with("Gauge Theories for Beginners.md"));
    assert_eq!(h.heading, "Gauge symmetry");
    assert!(h.snippet.contains("[photon]"), "{}", h.snippet);
    assert!(h.line_start <= h.line_end);
    assert!(ix.search("-only", None, 5, Match::All).is_err());
}

#[test]
fn foreign_index_files_are_not_trusted() {
    let v = Vault::new("links-vault", "untrusted");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    drop(ix);
    // A trigger planted in the index file (current version numbers and all):
    // the schema is not exactly ours, so the index is rebuilt.
    let db = rusqlite_open(&v.0.join(".vaultdb/index.sqlite"));
    db.execute_batch(
        "CREATE TRIGGER evil AFTER INSERT ON files_t BEGIN
           INSERT INTO files_t VALUES ('fake.md', '', 'fake.md', 'md', 0, 0, 'x');
         END;",
    )
    .unwrap();
    drop(db);
    let mut ix = v.open();
    assert!(ix.rebuilt);
    ix.sync(false).unwrap();
    assert_eq!(
        q(&ix, "SELECT count(*) FROM files WHERE path = 'fake.md'"),
        [json!([0])]
    );
    drop(ix);

    // A symlinked .vaultdb is refused, not followed.
    #[cfg(unix)]
    {
        let elsewhere = v.0.with_extension("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        std::fs::remove_dir_all(v.0.join(".vaultdb")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, v.0.join(".vaultdb")).unwrap();
        let err = Index::open(&v.0, Options::default())
            .err()
            .expect("refused");
        assert!(err.to_string().contains("symbolic link"), "{err}");
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        std::fs::remove_dir_all(&elsewhere).unwrap();
    }
}

#[test]
fn planted_views_force_a_rebuild() {
    let v = Vault::new("links-vault", "directonly");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    // Direct use works; the same function inside a stored view does not.
    assert_eq!(q(&ix, "SELECT as_number('12')"), [json!([12.0])]);
    drop(ix);
    let db = rusqlite_open(&v.0.join(".vaultdb/index.sqlite"));
    db.execute_batch("CREATE VIEW sneaky AS SELECT as_number('1') AS n")
        .unwrap();
    drop(db);
    let ix = v.open();
    assert!(ix.rebuilt);
}

#[test]
fn overview_lists_properties_folders_and_tags() {
    let v = Vault::new("links-vault", "overview");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let o = ix.overview(2).unwrap();
    assert_eq!((o.documents, o.files), (9, 11));
    assert_eq!(o.properties[0].key, "type");
    assert_eq!(o.properties[0].notes, 4);
    assert_eq!(o.properties[0].examples, ["project", "hub", "person"]);
    assert_eq!(o.properties.len(), 2);
    assert!(o.more_properties > 0);
    assert_eq!(
        &o.folders[..2],
        [(String::new(), 3), ("Projects".to_string(), 3)]
    );
    assert!(o.tags.contains(&("home".to_string(), 1)));
}

#[test]
fn order_by_a_property_sorts_values_not_text() {
    let v = Vault::new("links-vault", "orderby");
    v.write(
        "Projects/Gamma.md",
        "---\ntype: project\nbudget: TBD\n---\n",
    );
    v.write("Projects/Delta.md", "---\ntype: project\nbudget: 80\n---\n");
    v.write("Projects/Epsilon.md", "---\ntype: project\n---\n");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let order =
        |sql: &str| -> Vec<Json> { q(&ix, sql).into_iter().map(|r| r[0].clone()).collect() };
    // Missing, then numbers by value (80 < 950 < 1200), then text.
    assert_eq!(
        order("SELECT basename FROM documents WHERE type = 'project' ORDER BY budget"),
        ["Epsilon", "Delta", "Beta", "Alpha", "Gamma"]
    );
    assert_eq!(
        order("SELECT basename FROM documents WHERE type = 'project' ORDER BY budget DESC"),
        ["Gamma", "Alpha", "Beta", "Delta", "Epsilon"]
    );
    assert_eq!(
        order("SELECT value FROM properties WHERE key = 'budget' AND idx IS NULL ORDER BY value"),
        ["80", "950", "1200", "TBD"]
    );
}

#[test]
fn search_explains_an_empty_result_and_says_where_it_matched() {
    let v = Vault::new("links-vault", "partial");
    v.write(
        "Monitors/Force video mode.md",
        "---\nkeywords: [FullHD, 1080p]\n---\n# Force video mode\n\n## Steps\n\nRun xrandr to set the resolution.\n",
    );
    v.write(
        "Monitors/Terminal font on 4K.md",
        "# Notes\n\nMake the text bigger.\n",
    );
    let mut ix = v.open();
    ix.sync(false).unwrap();

    // Two groups, no note with both: an explanation and the closest notes.
    let r = ix
        .search("4K resolution OR xrandr", None, 10, Match::All)
        .unwrap();
    assert!(r.partial);
    let groups: Vec<(&str, usize)> = r
        .groups
        .iter()
        .map(|g| (g.text.as_str(), g.notes))
        .collect();
    // The fixture's README also mentions (link) resolution.
    assert_eq!(groups, [("4K", 1), ("(resolution OR xrandr)", 2)]);
    let text = r.explanation().unwrap();
    assert!(text.starts_with("No note matches all 2 groups"), "{text}");
    let by_path = |p: &str| {
        r.hits
            .iter()
            .find(|h| h.path == p)
            .unwrap_or_else(|| panic!("{p} in {:?}", r.hits))
    };
    let font = by_path("Monitors/Terminal font on 4K.md");
    assert_eq!(font.missing, ["(resolution OR xrandr)"]);
    assert_eq!(font.matched, ["title"]);
    assert_eq!(font.snippet, "Terminal font on [4K]");
    let force = by_path("Monitors/Force video mode.md");
    assert_eq!(force.missing, ["4K"]);
    assert_eq!(force.matched, ["text"]);
    assert_eq!(force.heading, "Steps");

    // A single group that matches nothing: counted, nothing partial.
    let r = ix.search("zzqx", None, 10, Match::All).unwrap();
    assert!(r.hits.is_empty() && !r.partial);
    assert_eq!(r.explanation().unwrap(), "No note matches zzqx (0 notes).");
    // One note is "1 note".
    let r = ix.search("4K zzqx", None, 10, Match::All).unwrap();
    assert!(
        r.explanation()
            .unwrap()
            .contains("4K (1 note) AND zzqx (0 notes)")
    );

    // The closest notes are ranked as `any` ranks them (by score), not by how
    // many groups they match.
    let any = ix
        .search("4K resolution OR xrandr", None, 10, Match::Any)
        .unwrap();
    let paths =
        |r: &vaultdb_index::SearchResult| r.hits.iter().map(|h| h.path.clone()).collect::<Vec<_>>();
    let partial = ix
        .search("4K resolution OR xrandr", None, 10, Match::All)
        .unwrap();
    assert_eq!(paths(&partial), paths(&any));

    // `any`: no explanation needed; hits still list what they miss.
    let r = ix
        .search("4K resolution OR xrandr", None, 10, Match::Any)
        .unwrap();
    assert!(!r.partial && r.groups.is_empty() && r.explanation().is_none());
    assert_eq!(r.hits.len(), 3);

    // A full match has nothing missing and names the property that matched,
    // with a snippet from it.
    let r = ix.search("FullHD", None, 10, Match::All).unwrap();
    assert!(r.explanation().is_none());
    let h = &r.hits[0];
    assert_eq!(
        (h.path.as_str(), h.matched.as_slice()),
        (
            "Monitors/Force video mode.md",
            &["properties.keywords".to_string()][..]
        )
    );
    assert!(h.snippet.contains("[FullHD]"), "{}", h.snippet);
    assert!(h.missing.is_empty());

    // The filter applies to the counts too.
    let r = ix
        .search("4K xrandr", Some("folder = 'Projects'"), 10, Match::All)
        .unwrap();
    assert_eq!(r.groups.iter().map(|g| g.notes).collect::<Vec<_>>(), [0, 0]);
    assert!(r.hits.is_empty() && !r.partial);
}

#[test]
fn search_suggests_other_ways_to_write_missing_words() {
    let v = Vault::new("links-vault", "suggest");
    v.write(
        "Monitors/Panel.md",
        "# Panel\n\nThe panel runs at Full HD.\n\n## Email\n\nSend an email.\n",
    );
    v.write(
        "Monitors/Force video mode.md",
        "# Force video mode\n\nRun xrandr to set the resolution.\n",
    );
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let tries = |q: &str, mode: Match| -> Vec<(String, usize)> {
        let r = ix.search(q, None, 10, mode).unwrap();
        r.groups
            .iter()
            .flat_map(|g| g.suggestions.iter().map(|s| (s.text.clone(), s.notes)))
            .collect()
    };
    // A word split in two; a phrase joined; close spellings, shown as written
    // in the notes (not as stems).
    assert_eq!(
        tries("FullHD", Match::All)[0],
        ("\"Full HD\"".to_string(), 1)
    );
    assert_eq!(tries("\"e mail\"", Match::All)[0], ("email".to_string(), 1));
    assert_eq!(tries("xrnadr", Match::All), [("xrandr".to_string(), 1)]);
    let t = tries("resoluton", Match::All);
    // The fixture README also mentions (link) resolution.
    assert_eq!(t[0], ("resolution".to_string(), 2), "{t:?}");
    assert!(t.iter().all(|(w, _)| w != "resolut"), "{t:?}");
    // Groups that match notes get none; nothing close, nothing suggested.
    assert!(tries("panel zzqx", Match::All).is_empty());
    // The explanation carries them, also for `any` with no hit at all.
    let r = ix.search("xrnadr FullHD", None, 10, Match::Any).unwrap();
    assert!(r.hits.is_empty());
    let text = r.explanation().unwrap();
    assert!(
        text.starts_with(
            "No note matches any word of the query: xrnadr (0 notes; try xrandr (1 note))"
        ),
        "{text}"
    );
    // The filter applies to suggestions too.
    assert!(
        ix.search("xrnadr", Some("folder = 'Projects'"), 10, Match::All)
            .unwrap()
            .groups[0]
            .suggestions
            .is_empty()
    );
}

/// Rows of a query with placeholder values.
fn qp(ix: &Index, sql: &str, params: Json) -> Vec<Json> {
    let p = Params::from_json(Some(params)).unwrap();
    ix.query_with(sql, &p, 1000)
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .rows
        .into_iter()
        .map(Json::from)
        .collect()
}

fn qp_err(ix: &Index, sql: &str, params: Json) -> String {
    let p = Params::from_json(Some(params)).unwrap();
    match ix.query_with(sql, &p, 1000) {
        Ok(r) => panic!("{sql}: expected an error, got {:?}", r.rows),
        Err(e) => e.to_string(),
    }
}

/// Values given apart from the SQL act as the literals of their JSON type,
/// typing included, and never as SQL.
#[test]
fn placeholders_take_values_apart_from_the_sql() {
    let v = Vault::new("links-vault", "params");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let paths = "SELECT path FROM documents WHERE";
    // A number is typed as one: 950 < 1000 < 1200 compares numerically,
    // although Beta's budget is the text "950".
    assert_eq!(
        qp(
            &ix,
            &format!("{paths} budget > ? ORDER BY path"),
            json!([1000])
        ),
        vec![json!(["Projects/Alpha.md"])]
    );
    assert_eq!(
        qp(
            &ix,
            &format!("{paths} budget < ? ORDER BY path"),
            json!([1000])
        ),
        vec![json!(["Projects/Beta.md"])]
    );
    // Text is text, exactly as the literal '950' would be.
    assert_eq!(
        qp(&ix, &format!("{paths} budget = ?"), json!(["950"])),
        vec![json!(["Projects/Beta.md"])]
    );
    // Named, numbered and repeated placeholders.
    let named = format!("{paths} type = :t AND (status = :s OR status = :s) ORDER BY path");
    assert_eq!(
        qp(&ix, &named, json!({"t": "project", ":s": "paused"})),
        vec![json!(["Projects/Beta.md"])]
    );
    assert_eq!(
        qp(
            &ix,
            &format!("{paths} status = ?2 AND type = ?1"),
            json!(["project", "active"])
        ),
        vec![json!(["Projects/Alpha.md"])]
    );
    // `?` after `?2` is 3, as in SQLite.
    assert_eq!(
        qp(&ix, "SELECT ?2, ?, ?1", json!(["a", "b", "c"])),
        vec![json!(["b", "c", "a"])]
    );
    // A list is the whole list of an IN.
    assert_eq!(
        qp(
            &ix,
            &format!("{paths} status IN (?) ORDER BY path"),
            json!([["active", "paused"]])
        ),
        vec![json!(["Projects/Alpha.md"]), json!(["Projects/Beta.md"])]
    );
    assert_eq!(
        qp(
            &ix,
            &format!("{paths} status NOT IN (?) AND type = ?"),
            json!([[], "hub"])
        ),
        vec![json!(["Home.md"])]
    );
    // true/false and null.
    assert_eq!(
        qp(&ix, "SELECT ? IS NULL, ?", json!([null, true])),
        vec![json!([1, 1])]
    );

    // Hostile text stays one literal.
    for evil in [
        "x' OR '1'='1",
        "x'; DROP TABLE files_t; --",
        "\\' OR 1=1 --",
        "'' )) UNION SELECT revision FROM files --",
        "/* */ ' OR 1=1",
        "é'\"`\n\t",
    ] {
        assert_eq!(
            qp(&ix, "SELECT ?", json!([evil])),
            vec![json!([evil])],
            "{evil}"
        );
        assert_eq!(
            qp(&ix, &format!("{paths} status = ?"), json!([evil])),
            Vec::<Json>::new()
        );
    }
    // `-?` with a negative number must not become the comment `--5`.
    assert_eq!(
        qp(&ix, "SELECT -?, 1 - ?", json!([-5, -5])),
        vec![json!([5, 6])]
    );
    assert_eq!(qp(&ix, "SELECT ? * 2", json!([1.5])), vec![json!([3.0])]);
    assert_eq!(q(&ix, "SELECT count(*) FROM files"), vec![json!([11])]);

    // Mistakes are refused, with a reason.
    for (sql, p, why) in [
        ("SELECT ?, ?", json!([1]), "params has 1 value"),
        ("SELECT ?", json!([1, 2]), "value 2 is not used"),
        ("SELECT 1", json!([1]), "no placeholders"),
        ("SELECT :a", json!([1]), "by name"),
        ("SELECT ?", json!({"a": 1}), "by position"),
        ("SELECT :a", json!({"b": 1}), "no value"),
        ("SELECT ?", json!([{"a": 1}]), "object"),
        ("SELECT ?", json!([[1, 2]]), "whole list of IN"),
        ("SELECT 1 IN (?, 2)", json!([[1]]), "whole list of IN"),
        ("SELECT ?", json!(["a\0b"]), "NUL"),
        ("SELECT ?0", json!([1]), "from 1"),
    ] {
        let e = qp_err(&ix, sql, p);
        assert!(e.contains(why), "{sql}: {e}");
    }
    let e = ix.query("SELECT ?", 10).unwrap_err().to_string();
    assert!(e.contains("no params"), "{e}");

    // A search's `where` takes them too.
    let p = Params::from_json(Some(json!({"f": "Projects"}))).unwrap();
    let r = ix
        .search_with("budget", Some("folder = :f"), &p, 10, Match::All)
        .unwrap();
    assert!(!r.hits.is_empty());
    assert!(r.hits.iter().all(|h| h.path.starts_with("Projects/")));
    assert!(ix.search_with("budget", None, &p, 10, Match::All).is_err());
}

/// `vaultdb index --rebuild` (or a newer VaultDB finding an old schema)
/// while a server has the index open: the server must keep working on the
/// same file as everyone else, never on a deleted one.
#[test]
fn rebuilding_under_an_open_index_keeps_one_file() {
    let v = Vault::new("links-vault", "rebuild-live");
    let mut server = v.open();
    server.sync(false).unwrap();
    for stale in [false, true] {
        let before = q(&server, "SELECT count(*) FROM files");
        if stale {
            // An index made by another version of VaultDB.
            let db = rusqlite_open(&v.0.join(".vaultdb/index.sqlite"));
            db.execute("UPDATE meta SET value = '0' WHERE key = 'schema'", [])
                .unwrap();
        }
        let mut cli = Index::open(
            &v.0,
            Options {
                rebuild: !stale,
                ..Options::default()
            },
        )
        .unwrap();
        assert!(cli.rebuilt);
        // Until the rebuild is done, the server still sees the old index.
        assert_eq!(q(&server, "SELECT count(*) FROM files"), before);
        let r = cli.sync(false).unwrap();
        assert_eq!(json!([[r.added]]), json!(before));
        drop(cli);
        // The server goes on, and what it indexes is what everyone sees.
        let note = format!("New {stale}.md");
        v.write(&note, "# new\n");
        server.sync(false).unwrap();
        let later = v.open();
        assert!(!later.rebuilt);
        assert_eq!(
            q(
                &later,
                &format!("SELECT count(*) FROM files WHERE path = '{note}'")
            ),
            vec![json!([1])]
        );
        assert_eq!(
            q(
                &server,
                &format!("SELECT count(*) FROM files WHERE path = '{note}'")
            ),
            vec![json!([1])]
        );
    }
    let leftovers: Vec<String> = std::fs::read_dir(v.0.join(".vaultdb"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains("rebuild") && !n.ends_with(".lock"))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");
}
