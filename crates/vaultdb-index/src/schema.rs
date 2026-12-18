//! The index schema. Internal tables end in `_t`/`_rows`; users and agents
//! query the views, whose columns are listed in `sql::rewrite::RELATIONS`.
//! The views name columns as the API does (`frontmatter`, `properties`),
//! whatever the internal tables call them.
//!
//! Everything here is derived from the vault and disposable (C1): when
//! [`VERSION`] or the analyzer changes, the index file is deleted and rebuilt.

/// Bump when the schema or the meaning of any stored value changes.
pub const VERSION: &str = "6";

/// Stemmers and their version: a change means different tokens (D3).
pub fn analyzer_version() -> String {
    format!("vaultdb en es / frostem {}", frostem_version())
}

fn frostem_version() -> &'static str {
    // Keep in step with Cargo.toml; the stemming rules are versioned by date.
    "1.20260821.8"
}

pub const SCHEMA: &str = r#"
CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);

CREATE TABLE files_t (
    path TEXT PRIMARY KEY,
    folder TEXT NOT NULL,
    name TEXT NOT NULL,
    ext TEXT NOT NULL,
    size INTEGER NOT NULL,
    mtime_ns INTEGER NOT NULL,
    revision TEXT NOT NULL
);

CREATE TABLE documents_t (
    id INTEGER PRIMARY KEY,
    path TEXT NOT NULL UNIQUE,
    folder TEXT NOT NULL,
    basename TEXT NOT NULL,
    fm_status TEXT NOT NULL,
    fm_error TEXT,
    props BLOB NOT NULL,          -- JSONB; scalars as text (late typing, D2)
    body_line INTEGER NOT NULL,
    lines INTEGER NOT NULL
);

CREATE TABLE property_rows (doc_id INTEGER NOT NULL, key TEXT NOT NULL, idx INTEGER, value TEXT, kind TEXT NOT NULL);
CREATE INDEX property_rows_doc ON property_rows(doc_id);
CREATE INDEX property_rows_key ON property_rows(key, idx, doc_id);

CREATE TABLE sections_t (id INTEGER PRIMARY KEY, doc_id INTEGER NOT NULL, heading TEXT NOT NULL,
                         level INTEGER NOT NULL, line_start INTEGER NOT NULL, line_end INTEGER NOT NULL);
CREATE INDEX sections_doc ON sections_t(doc_id);

CREATE TABLE link_rows (id INTEGER PRIMARY KEY, doc_id INTEGER NOT NULL, line INTEGER NOT NULL, kind TEXT NOT NULL,
                        embed INTEGER NOT NULL, target TEXT NOT NULL, subpath TEXT, display TEXT,
                        external INTEGER NOT NULL, resolved TEXT, status TEXT NOT NULL,
                        -- vaultdb_core::link_key: which added or removed paths can change it
                        target_key TEXT);
CREATE INDEX link_rows_doc ON link_rows(doc_id);
CREATE INDEX link_rows_key ON link_rows(target_key);
CREATE INDEX link_rows_resolved ON link_rows(resolved);

CREATE TABLE tag_rows (doc_id INTEGER NOT NULL, tag TEXT NOT NULL, source TEXT NOT NULL, line INTEGER NOT NULL);
CREATE INDEX tag_rows_doc ON tag_rows(doc_id);
CREATE INDEX tag_rows_tag ON tag_rows(tag COLLATE NOCASE);

CREATE TABLE task_rows (doc_id INTEGER NOT NULL, line INTEGER NOT NULL, status TEXT NOT NULL, text TEXT NOT NULL);
CREATE INDEX task_rows_doc ON task_rows(doc_id);

-- Full-text search (D3). Document rows rank; their text is not stored (the
-- vault is the content). Section rows locate hits and give snippets.
CREATE VIRTUAL TABLE docs_fts USING fts5(title, props, body, tokenize = 'vaultdb en es',
                                         content = '', contentless_delete = 1);
CREATE VIRTUAL TABLE sections_fts USING fts5(heading, body, tokenize = 'vaultdb en es');
CREATE VIRTUAL TABLE fts_vocab USING fts5vocab(docs_fts, row);
-- A deleted row's terms leave the full-text index at once, not at a later
-- merge of its segments: text deleted for good does not stay readable.
-- (docs_fts cannot: see `Index::scrub_deleted`.)
INSERT INTO sections_fts(sections_fts, rank) VALUES ('secure-delete', 1);

-- The change log (D31): what each sync found changed, read with a cursor
-- (`changes`). AUTOINCREMENT: numbers are never reused after pruning.
CREATE TABLE changes_t (seq INTEGER PRIMARY KEY AUTOINCREMENT, at TEXT NOT NULL, kind TEXT NOT NULL,
                        path TEXT NOT NULL, old_path TEXT, revision TEXT, previous_revision TEXT,
                        origin TEXT NOT NULL);
-- Writes VaultDB is about to make, so the sync that finds them records
-- them as VaultDB's (and pairs its moves exactly).
CREATE TABLE intents_t (id INTEGER PRIMARY KEY, kind TEXT NOT NULL, path TEXT NOT NULL,
                        old_path TEXT, revision TEXT, at_ns INTEGER NOT NULL);

-- User-facing relations (§15).
CREATE VIEW files AS
  SELECT path, folder, name, ext, size,
         strftime('%Y-%m-%dT%H:%M:%SZ', mtime_ns / 1000000000, 'unixepoch') AS modified, revision
  FROM files_t;
CREATE VIEW documents AS
  SELECT d.path, d.folder, d.basename, f.size,
         strftime('%Y-%m-%dT%H:%M:%SZ', f.mtime_ns / 1000000000, 'unixepoch') AS modified, f.revision,
         d.fm_status AS frontmatter, d.fm_error AS frontmatter_error, d.lines, d.props AS properties
  FROM documents_t d JOIN files_t f ON f.path = d.path;
CREATE VIEW properties AS
  SELECT d.path, r.key, r.idx, r.value, r.kind FROM property_rows r JOIN documents_t d ON d.id = r.doc_id;
CREATE VIEW sections AS
  SELECT d.path, s.heading, s.level, s.line_start, s.line_end FROM sections_t s JOIN documents_t d ON d.id = s.doc_id;
CREATE VIEW links AS
  SELECT d.path, l.line, l.kind, l.embed, l.target, l.subpath, l.display, l.resolved, l.status
  FROM link_rows l JOIN documents_t d ON d.id = l.doc_id;
CREATE VIEW tags AS
  SELECT d.path, t.tag, t.source, t.line FROM tag_rows t JOIN documents_t d ON d.id = t.doc_id;
CREATE VIEW tasks AS
  SELECT d.path, t.line, t.status, t.status <> ' ' AS done, t.text FROM task_rows t JOIN documents_t d ON d.id = t.doc_id;
-- Conflict copies (§18.3): files, but not documents.
CREATE VIEW conflicts AS
  SELECT path,
         substr(path, 1, instr(path, '.conflict.') - 1) || '.' || ext AS original,
         size, strftime('%Y-%m-%dT%H:%M:%SZ', mtime_ns / 1000000000, 'unixepoch') AS modified
  FROM files_t WHERE name LIKE '%.conflict.%';
"#;
