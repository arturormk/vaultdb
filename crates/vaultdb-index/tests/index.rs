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

/// The changes after `since`, as (kind, path, old_path, origin).
/// kind, path, old path, origin.
type Ev = (String, String, Option<String>, String);

fn log(ix: &Index, since: &str) -> (Vec<Ev>, String) {
    let c = ix.changes(Some(since), None, 1000).unwrap();
    assert!(!c.reset && !c.more, "{c:?}");
    let rows = c
        .changes
        .into_iter()
        .map(|c| (c.kind, c.path, c.old_path, c.origin))
        .collect();
    (rows, c.cursor)
}

fn ev(kind: &str, path: &str, old: Option<&str>, origin: &str) -> Ev {
    (
        kind.into(),
        path.into(),
        old.map(String::from),
        origin.into(),
    )
}

#[test]
fn change_log_records_what_each_sync_found() {
    let v = Vault::new("links-vault", "changes");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    // The first sync is the starting point: nothing recorded.
    let start = ix.changes(None, None, 10).unwrap();
    assert!(start.changes.is_empty() && !start.reset);
    let (rows, cur) = log(&ix, &start.cursor);
    assert!(rows.is_empty());
    assert_eq!(cur, start.cursor);

    // Created, modified (with both revisions), deleted.
    v.write("New.md", "# New\n");
    ix.sync(false).unwrap();
    v.write("Home.md", "# Home, rewritten at a different length\n");
    std::fs::remove_file(v.0.join("People/Ana.md")).unwrap();
    ix.sync(false).unwrap();
    let c = ix.changes(Some(&start.cursor), None, 1000).unwrap();
    let kinds: Vec<(&str, &str)> = c
        .changes
        .iter()
        .map(|c| (c.kind.as_str(), c.path.as_str()))
        .collect();
    assert_eq!(
        kinds,
        [
            ("created", "New.md"),
            ("modified", "Home.md"),
            ("deleted", "People/Ana.md")
        ]
    );
    assert!(c.changes.iter().all(|c| c.origin == "external"));
    let home = &c.changes[1];
    assert!(home.revision.is_some() && home.previous_revision.is_some());
    assert_ne!(home.revision, home.previous_revision);
    assert!(c.changes[2].revision.is_none() && c.changes[2].previous_revision.is_some());
    assert!(c.changes[0].previous_revision.is_none());
    let cur = c.cursor;

    // Seqs increase; a save with the same content records nothing.
    assert!(c.changes.windows(2).all(|w| w[0].seq < w[1].seq));
    let same = std::fs::read(v.0.join("Home.md")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    std::fs::write(v.0.join("Home.md"), same).unwrap();
    ix.sync(false).unwrap();
    let (rows, cur2) = log(&ix, &cur);
    assert!(rows.is_empty(), "{rows:?}");
    assert_eq!(cur2, cur);

    // A rename outside VaultDB is one move, with the old path.
    std::fs::rename(v.0.join("New.md"), v.0.join("Projects/Renamed.md")).unwrap();
    ix.sync(false).unwrap();
    let (rows, cur) = log(&ix, &cur);
    assert_eq!(
        rows,
        [ev(
            "moved",
            "Projects/Renamed.md",
            Some("New.md"),
            "external"
        )]
    );

    // A folder renamed outside VaultDB: one move per file, even for files
    // with identical content (paired by name).
    v.write("Twins/a.md", "same\n");
    v.write("Twins/b.md", "same\n");
    ix.sync(false).unwrap();
    let (_, cur) = log(&ix, &cur);
    std::fs::rename(v.0.join("Twins"), v.0.join("Pairs")).unwrap();
    ix.sync(false).unwrap();
    let (rows, cur) = log(&ix, &cur);
    assert_eq!(
        rows,
        [
            ev("moved", "Pairs/a.md", Some("Twins/a.md"), "external"),
            ev("moved", "Pairs/b.md", Some("Twins/b.md"), "external"),
        ]
    );

    // Identical files moved to new names in one sync: which went where is
    // unknowable, so deletions and creations, not guessed moves.
    std::fs::rename(v.0.join("Pairs/a.md"), v.0.join("Pairs/x.md")).unwrap();
    std::fs::rename(v.0.join("Pairs/b.md"), v.0.join("Pairs/y.md")).unwrap();
    ix.sync(false).unwrap();
    let (rows, cur) = log(&ix, &cur);
    assert_eq!(
        rows,
        [
            ev("deleted", "Pairs/a.md", None, "external"),
            ev("deleted", "Pairs/b.md", None, "external"),
            ev("created", "Pairs/x.md", None, "external"),
            ev("created", "Pairs/y.md", None, "external"),
        ]
    );

    // A folder filter keeps moves into or out of the folder.
    std::fs::rename(v.0.join("Pairs/x.md"), v.0.join("Moved-out.md")).unwrap();
    v.write("Elsewhere.md", "elsewhere\n");
    ix.sync(false).unwrap();
    let f = ix.changes(Some(&cur), Some("Pairs/"), 100).unwrap();
    let paths: Vec<&str> = f.changes.iter().map(|c| c.path.as_str()).collect();
    assert_eq!(paths, ["Moved-out.md"]);
    // The cursor passes the filtered-out change too.
    let (rows, _) = log(&ix, &f.cursor);
    assert!(rows.is_empty());

    // Paging with limit: `more`, and the cursor continues after the page.
    let p = ix.changes(Some(&start.cursor), None, 2).unwrap();
    assert!(p.more && p.changes.len() == 2);
    let rest = ix.changes(Some(&p.cursor), None, 1000).unwrap();
    assert_eq!(rest.changes[0].seq, p.changes[1].seq + 1);
}

#[test]
fn change_log_labels_vaultdb_writes() {
    use vaultdb_index::Intent;
    let v = Vault::new("links-vault", "intents");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let cur = ix.changes(None, None, 1).unwrap().cursor;
    let rev = |text: &str| vaultdb_core::revision(text.as_bytes());

    // Announced writes are VaultDB's; so are the conflict copies it makes.
    ix.expect(&[Intent::Write {
        path: "Own.md".into(),
        revision: rev("own\n"),
    }])
    .unwrap();
    v.write("Own.md", "own\n");
    // Announced, but another program wrote other content: external.
    ix.expect(&[Intent::Write {
        path: "Theirs.md".into(),
        revision: rev("mine\n"),
    }])
    .unwrap();
    v.write("Theirs.md", "theirs\n");
    v.write("Home.conflict.20261215T100000Z.md", "kept\n");
    // A move VaultDB made, with the content written on the way: a move.
    ix.expect(&[Intent::Move {
        from: "Projects/Beta.md".into(),
        to: "Archive/Beta.md".into(),
    }])
    .unwrap();
    std::fs::rename(v.0.join("Projects/Beta.md"), v.0.join("Archive/Beta.md")).unwrap();
    std::fs::write(
        v.0.join("Archive/Beta.md"),
        "rewritten links, longer than before\n",
    )
    .unwrap();
    // A move into the trash, which is not indexed: a deletion.
    ix.expect(&[Intent::Move {
        from: "People/Ana.md".into(),
        to: ".trash/People/Ana.md".into(),
    }])
    .unwrap();
    std::fs::create_dir_all(v.0.join(".trash/People")).unwrap();
    std::fs::rename(v.0.join("People/Ana.md"), v.0.join(".trash/People/Ana.md")).unwrap();
    // A delete and a create with the same content are not taken for a move.
    let readme = std::fs::read_to_string(v.0.join("README.md")).unwrap();
    ix.expect(&[
        Intent::Delete {
            path: "README.md".into(),
        },
        Intent::Write {
            path: "README2.md".into(),
            revision: rev(&readme),
        },
    ])
    .unwrap();
    std::fs::remove_file(v.0.join("README.md")).unwrap();
    v.write("README2.md", &readme);
    // Withdrawn: the write did not happen, so a later one is external.
    let ids = ix
        .expect(&[Intent::Write {
            path: "Later.md".into(),
            revision: rev("later\n"),
        }])
        .unwrap();
    ix.forget(&ids).unwrap();
    v.write("Later.md", "later\n");
    ix.sync(false).unwrap();

    let (rows, cur) = log(&ix, &cur);
    assert_eq!(
        rows,
        [
            ev(
                "moved",
                "Archive/Beta.md",
                Some("Projects/Beta.md"),
                "vaultdb"
            ),
            ev(
                "created",
                "Home.conflict.20261215T100000Z.md",
                None,
                "vaultdb"
            ),
            ev("created", "Later.md", None, "external"),
            ev("created", "Own.md", None, "vaultdb"),
            ev("deleted", "People/Ana.md", None, "vaultdb"),
            ev("deleted", "README.md", None, "vaultdb"),
            ev("created", "README2.md", None, "vaultdb"),
            ev("created", "Theirs.md", None, "external"),
        ]
    );

    // A folder VaultDB moved: every file in it, as VaultDB's moves.
    ix.expect(&[Intent::MoveDir {
        from: "Projects".into(),
        to: "Old/Projects".into(),
    }])
    .unwrap();
    std::fs::create_dir_all(v.0.join("Old")).unwrap();
    std::fs::rename(v.0.join("Projects"), v.0.join("Old/Projects")).unwrap();
    ix.sync(false).unwrap();
    let (rows, _) = log(&ix, &cur);
    assert!(!rows.is_empty());
    for (kind, path, old, origin) in &rows {
        assert_eq!(
            (kind.as_str(), origin.as_str()),
            ("moved", "vaultdb"),
            "{rows:?}"
        );
        assert_eq!(Some(path.replacen("Old/", "", 1)), old.clone());
    }
}

#[test]
fn change_log_cursors_reset_when_they_cannot_continue() {
    let v = Vault::new("links-vault", "reset");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let start = ix.changes(None, None, 1).unwrap().cursor;
    v.write("A.md", "a\n");
    ix.sync(false).unwrap();
    let after = ix.changes(Some(&start), None, 10).unwrap();
    assert_eq!(after.changes.len(), 1);

    // Not a cursor: refused.
    for bad in ["", "12", "x:y", ":3", "abc:-1"] {
        assert!(ix.changes(Some(bad), None, 10).is_err(), "{bad:?}");
    }
    // Another log's cursor, or one from the future: reset, with the current cursor.
    let other = ix.changes(Some("0123456789abcdef:0"), None, 10).unwrap();
    assert!(other.reset && other.changes.is_empty());
    assert_eq!(other.cursor, after.cursor);
    let (id, seq) = after.cursor.rsplit_once(':').unwrap();
    let future = format!("{id}:{}", seq.parse::<i64>().unwrap() + 5);
    assert!(ix.changes(Some(&future), None, 10).unwrap().reset);

    // Events past their age are pruned at the next sync; cursors before
    // them reset, the current one continues.
    {
        let db = rusqlite::Connection::open(v.0.join(".vaultdb/index.sqlite")).unwrap();
        db.execute("UPDATE changes_t SET at = '2000-01-01T00:00:00Z'", [])
            .unwrap();
    }
    ix.sync(false).unwrap();
    assert!(ix.changes(Some(&start), None, 10).unwrap().reset);
    let now = ix.changes(Some(&after.cursor), None, 10).unwrap();
    assert!(!now.reset && now.changes.is_empty());
    v.write("B.md", "b\n");
    ix.sync(false).unwrap();
    assert_eq!(
        ix.changes(Some(&after.cursor), None, 10)
            .unwrap()
            .changes
            .len(),
        1
    );
    drop(ix);

    // A rebuilt index has a new log: every old cursor resets, and the
    // rebuild itself records nothing.
    let mut ix = Index::open(
        &v.0,
        Options {
            rebuild: true,
            ..Default::default()
        },
    )
    .unwrap();
    ix.sync(false).unwrap();
    let r = ix.changes(Some(&after.cursor), None, 10).unwrap();
    assert!(r.reset);
    assert_ne!(r.cursor.split(':').next(), after.cursor.split(':').next());
    assert!(
        ix.changes(Some(&r.cursor), None, 10)
            .unwrap()
            .changes
            .is_empty()
    );
}

/// A revision the writer already knows is used instead of reading the file,
/// but only while the file keeps the size and mtime it had when told; a
/// sync forgets what it was told either way.
#[test]
fn known_revisions_spare_reading_large_files() {
    let rev_of = |ix: &Index, p: &str| {
        q(
            ix,
            &format!("SELECT revision FROM files WHERE path = '{p}'"),
        )[0][0]
            .clone()
    };
    let v = Vault::new("links-vault", "known-rev");
    let mut ix = v.open();
    ix.sync(false).unwrap();

    // Told a revision that is not the content's: the index takes it, which
    // shows the file was not read (the engine only says what it checked).
    v.write("assets/a.bin", "a");
    ix.know_revision("assets/a.bin", "blake3:told").unwrap();
    ix.sync(false).unwrap();
    assert_eq!(rev_of(&ix, "assets/a.bin"), json!("blake3:told"));

    // Changed after it was told: hashed as usual.
    v.write("assets/b.bin", "b");
    ix.know_revision("assets/b.bin", "blake3:told").unwrap();
    v.write("assets/b.bin", "b, longer");
    ix.sync(false).unwrap();
    assert_eq!(
        rev_of(&ix, "assets/b.bin"),
        json!(format!("blake3:{}", blake3_hex(b"b, longer")))
    );

    // Told, but the sync that used nothing still forgets it.
    v.write("assets/c.bin", "c");
    ix.know_revision("assets/c.bin", "blake3:told").unwrap();
    std::fs::remove_file(v.0.join("assets/c.bin")).unwrap();
    ix.sync(false).unwrap();
    v.write("assets/c.bin", "c");
    ix.sync(false).unwrap();
    assert_eq!(
        rev_of(&ix, "assets/c.bin"),
        json!(format!("blake3:{}", blake3_hex(b"c")))
    );
}

/// `sync_paths` after each change gives the same index as building it from
/// scratch: random notes created, rewritten and deleted, with links of every
/// kind between names that collide, and now and then a change indexed by
/// another `Index` on the same file (as the CLI does beside a server).
#[test]
fn sync_paths_matches_a_fresh_index() {
    let v = Vault::new("links-vault", "sync-paths");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    let other_dir =
        std::env::temp_dir().join(format!("vaultdb-index-sp-other-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&other_dir);
    std::fs::create_dir_all(&other_dir).unwrap();

    let mut seed: u64 = 0x5eed;
    let mut rnd = move |n: usize| {
        seed = seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        ((seed >> 33) as usize) % n
    };
    let names = [
        "Plan", "Alpha", "Beta", "Ana", "Home", "New", "new", "Plan.md",
    ];
    let folders = ["", "Projects/", "Archive/", "X/Y/", "People/"];
    let targets = [
        "[[Plan]]",
        "[[Projects/Plan]]",
        "[[new]]",
        "[[New.md]]",
        "[[Y/New]]",
        "[[Plan.md]]",
        "[Plan](Plan.md)",
        "[up](../Archive/Plan.md)",
        "[here](./Beta.md)",
        "[root](/Home.md)",
        "[dot](.)",
        "[up](..)",
        "![[pic.png]]",
        "[[Ana#Intro]]",
        "[ext](https://x.org/Plan)",
    ];
    let mut mtime = std::time::SystemTime::now() - std::time::Duration::from_secs(10_000);
    let mut touch = |p: &Path| {
        mtime += std::time::Duration::from_secs(1);
        std::fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(mtime)
            .unwrap();
    };
    let dump = |ix: &Index| {
        [
            "SELECT path, revision FROM files ORDER BY path",
            "SELECT path, line, kind, target, resolved, status FROM links ORDER BY path, line, target",
            "SELECT path, key, idx, value FROM properties ORDER BY path, key, idx",
            "SELECT path, tag FROM tags ORDER BY path, tag",
        ]
        .iter()
        .map(|sql| q(ix, sql))
        .collect::<Vec<_>>()
    };
    for round in 0..60 {
        let rel = format!("{}{}", folders[rnd(folders.len())], names[rnd(names.len())]);
        let rel = if rel.ends_with(".md") {
            rel
        } else {
            format!("{rel}.md")
        };
        let rel = if rnd(8) == 0 {
            rel.replace(".md", ".png").replace("Plan", "pic")
        } else {
            rel
        };
        let p = v.0.join(&rel);
        let mut touched = vec![rel.clone()];
        if p.exists() && rnd(3) == 0 {
            std::fs::remove_file(&p).unwrap();
        } else {
            let links: Vec<&str> = (0..rnd(4)).map(|_| targets[rnd(targets.len())]).collect();
            v.write(
                &rel,
                &format!(
                    "---\nn: {round}\ntags: [t{}]\n---\n{}\n",
                    rnd(3),
                    links.join(" ")
                ),
            );
            touch(&p);
        }
        if rnd(10) == 0 {
            // Also a path that is not part of the vault, and one that is gone.
            touched.push(".obsidian/x.md".into());
            touched.push("No/such.md".into());
        }
        if rnd(6) == 0 {
            // Indexed by someone else: this `Index` must notice.
            Index::open(&v.0, Options::default())
                .unwrap()
                .sync(false)
                .unwrap();
        } else {
            ix.sync_paths(&touched).unwrap();
        }
        let mut fresh = Index::open(
            &v.0,
            Options {
                index_path: Some(other_dir.join(format!("{round}.sqlite"))),
                rebuild: true,
                ..Default::default()
            },
        )
        .unwrap();
        fresh.sync(false).unwrap();
        assert_eq!(dump(&ix), dump(&fresh), "round {round}: {rel}");
    }
    std::fs::remove_dir_all(&other_dir).unwrap();
}

/// With checkpoints deferred, writes leave them to a `Checkpointer` on
/// another connection, which copies the whole log while the index stays open.
#[test]
fn deferred_checkpoints_are_left_to_the_checkpointer() {
    let v = Vault::new("links-vault", "checkpoint");
    let mut ix = v.open();
    ix.sync(false).unwrap();
    ix.defer_checkpoints().unwrap();
    let ck = vaultdb_index::Checkpointer::open(ix.path()).unwrap();
    ck.run(i64::MAX).unwrap();
    // Far more than SQLite's own threshold of 1,000 pages.
    for i in 0..300 {
        v.write(
            &format!("Bulk/n{i}.md"),
            &format!("# {i}\n{}\n", "text ".repeat(400)),
        );
        ix.sync_paths(&[format!("Bulk/n{i}.md")]).unwrap();
    }
    let (log, copied) = ck.run(i64::MAX).unwrap();
    assert!(
        log > 1000,
        "the log was checkpointed by the writer: {log} pages"
    );
    assert_eq!(copied, log);
    assert_eq!(
        q(&ix, "SELECT count(*) FROM documents WHERE folder = 'Bulk'"),
        vec![json!([300])]
    );
    // Past the limit, the log starts over: the next write is at its start.
    // (With no write racing the checkpoint, it would start over anyway; the
    // case `RESTART` is for, steady writes, was checked against a server.)
    ck.run(10).unwrap();
    v.write("Bulk/last.md", "# last\n");
    ix.sync_paths(&["Bulk/last.md"]).unwrap();
    let (log, _) = ck.run(i64::MAX).unwrap();
    assert!(log < 100, "the log did not start over: {log} pages");
}
