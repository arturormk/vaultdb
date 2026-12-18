//! VaultDB's derived index (C1): a SQLite file, by default
//! `<vault>/.vaultdb/index.sqlite`, rebuilt from the vault at any time.
//!
//! - [`Index::open`] creates it, or rebuilds it when the schema or the
//!   analyzer changed (a stale index is never reused). A rebuild never deletes
//!   a file other processes may have open: the new index is built beside it
//!   and copied in when complete (see [`Index::sync`]).
//! - [`Index::sync`] brings it up to date incrementally: unchanged size and
//!   mtime skip a file; otherwise its revision decides; removed files go.
//! - [`Index::query`] runs VaultDB SQL (D2), read-only.
//! - [`Index::search`] runs full-text search (D3).

pub mod changes;
pub mod fts;
pub mod schema;
pub mod sql;

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use serde_json::Value as Json;
use vaultdb_core::{FileEntry, Resolver, ScanOptions, is_conflict_copy, parse_note, revision};

pub use changes::{Change, Changes, Intent};
pub use fts::{Group, Hit, Match, SearchResult, Suggestion};
pub use sql::Params;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Core(#[from] vaultdb_core::Error),
    #[error("index database: {0}")]
    Sql(#[from] rusqlite::Error),
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("query: {0}")]
    Query(String),
    #[error("search: {0}")]
    Search(String),
    #[error("refusing to use the index: {0}")]
    Unsafe(String),
    #[error("index database busy: {0}")]
    Busy(String),
}

pub type Result<T> = std::result::Result<T, Error>;

fn io(path: &Path) -> impl FnOnce(std::io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.display().to_string(),
        source,
    }
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Index file; default `<vault>/.vaultdb/index.sqlite`.
    pub index_path: Option<PathBuf>,
    pub scan: ScanOptions,
    /// Discard any existing index and build it again.
    pub rebuild: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct SyncReport {
    pub files: usize,
    pub documents: usize,
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
    /// Changed mtime but identical content.
    pub touched: usize,
    pub errors: Vec<String>,
    pub elapsed_ms: u128,
    /// Directories that are part of the vault (`""` is the root).
    pub dirs: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Json>>,
    /// More rows existed than the limit.
    pub truncated: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Info {
    pub vault: PathBuf,
    pub index: PathBuf,
    pub schema: String,
    pub analyzer: String,
    pub files: i64,
    pub documents: i64,
    pub fm_errors: i64,
    pub links: i64,
    pub unresolved_links: i64,
    pub conflicts: i64,
    pub last_sync: Option<String>,
}

/// How a property is used across the vault.
#[derive(Debug, Clone, PartialEq)]
pub struct PropertyStat {
    pub key: String,
    /// Documents that have it.
    pub notes: i64,
    /// Kinds seen: text, list, map, null.
    pub kinds: Vec<String>,
    /// Most common values (text, at most 3, shortened).
    pub examples: Vec<String>,
}

/// What a newcomer (person or agent) needs to start querying a vault.
#[derive(Debug, Clone, PartialEq)]
pub struct Overview {
    pub documents: i64,
    pub files: i64,
    /// Folders with the most documents (at most 30).
    pub folders: Vec<(String, i64)>,
    /// Every property, most used first (at most `max_properties`).
    pub properties: Vec<PropertyStat>,
    /// Properties not listed because of the limit.
    pub more_properties: i64,
    /// Most used tags (at most 30).
    pub tags: Vec<(String, i64)>,
}

pub struct Index {
    /// The index file, or during a rebuild the new index being built.
    conn: Connection,
    root: PathBuf,
    path: PathBuf,
    opts: Options,
    /// Set when `open` had to create the index from scratch.
    pub rebuilt: bool,
    /// A rebuild waiting for its first sync. Declared after `conn`, so the
    /// connection closes before the files are removed.
    rebuild: Option<Rebuild>,
    /// Syncs completed by this `Index` (to wake whoever waits for changes).
    syncs: u64,
    /// Revisions known without reading the file (a large upload hashed
    /// before it was committed), by path: size, mtime and revision. The next
    /// sync uses one only if the file still has that size and mtime, and
    /// forgets them all.
    known: HashMap<String, (u64, i64, String)>,
    /// Link tables over the paths in `files_t` as of the last sync, with
    /// the connection's `data_version` then: another connection's change
    /// to the index makes the next sync build them again.
    resolver: Option<(Resolver, i64)>,
    /// Checkpoints are left to a [`Checkpointer`] (see
    /// [`Index::defer_checkpoints`]).
    deferred: bool,
}

/// A second connection to the index that moves the write-ahead log into the
/// index file, so the connection that writes never has to: SQLite's own
/// checkpoint runs inside whichever commit fills the log, and flushes the
/// index file to disk there (10–60 ms every ~1,000 pages on a busy disk).
pub struct Checkpointer {
    conn: Connection,
}

impl Checkpointer {
    /// Open a connection to the index file at `path`.
    pub fn open(path: &Path) -> Result<Checkpointer> {
        Ok(Checkpointer {
            conn: connect(path)?,
        })
    }

    /// Copy what the log holds into the index file, without waiting for
    /// readers or writers (`PASSIVE`): a writer meanwhile just goes on
    /// appending. Returns the log's size and how much of it is now copied,
    /// in pages.
    ///
    /// The log starts over only when a write begins with all of it copied,
    /// which under steady writes rarely happens: past `limit` pages, the
    /// rest is copied with writers held back (`TRUNCATE`), which is quick
    /// right after a `PASSIVE` one, and the log is emptied.
    pub fn run(&self, limit: i64) -> Result<(i64, i64)> {
        let (log, copied) = self.checkpoint("PASSIVE")?;
        if log > limit {
            return self.checkpoint("RESTART");
        }
        Ok((log, copied))
    }

    fn checkpoint(&self, mode: &str) -> Result<(i64, i64)> {
        Ok(self
            .conn
            .query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| {
                Ok((r.get(1)?, r.get(2)?))
            })?)
    }
}

/// An index being rebuilt beside the live one. Other processes (a server, a
/// watcher) may have the live file open, and deleting it would leave them
/// working on a file nobody else sees. So the new index is built in
/// `<index>.rebuild`, then copied over the live file with SQLite's backup
/// API, in one write transaction: readers see the old index or the new one.
struct Rebuild {
    tmp: PathBuf,
    /// One rebuild at a time (`<index>.rebuild.lock`).
    _lock: std::fs::File,
}

impl Drop for Rebuild {
    fn drop(&mut self) {
        remove_db(&self.tmp);
    }
}

/// Remove a database file and its companions, if present.
fn remove_db(p: &Path) {
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let _ = std::fs::remove_file(format!("{}{suffix}", p.display()));
    }
}

/// Files that belong to the index at `path`, by suffix.
const OWN_SUFFIXES: [&str; 10] = [
    "",
    "-wal",
    "-shm",
    "-journal",
    ".lock",
    ".rebuild",
    ".rebuild-wal",
    ".rebuild-shm",
    ".rebuild-journal",
    ".rebuild.lock",
];

fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    PathBuf::from(format!("{}{suffix}", path.display()))
}

fn create_schema(conn: &mut Connection, root: &Path) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute_batch(schema::SCHEMA)?;
    tx.execute(
        "INSERT INTO meta VALUES ('schema', ?1), ('analyzer', ?2), ('vault', ?3), ('log_id', ?4)",
        params![
            schema::VERSION,
            schema::analyzer_version(),
            root.display().to_string(),
            changes::new_log_id(root),
        ],
    )?;
    tx.commit()?;
    Ok(())
}

fn not_a_database(e: &Error) -> bool {
    matches!(
        e,
        Error::Sql(rusqlite::Error::SqliteFailure(f, _))
            if f.code == rusqlite::ErrorCode::NotADatabase
    )
}

fn connect(path: &Path) -> Result<Connection> {
    let conn = Connection::open(path)?;
    // The index file may come from elsewhere (a synced or shared vault): do not
    // let its schema run anything but built-in, innocuous SQL.
    use rusqlite::config::DbConfig;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_DEFENSIVE, true)?;
    conn.set_db_config(DbConfig::SQLITE_DBCONFIG_TRUSTED_SCHEMA, false)?;
    conn.busy_timeout(std::time::Duration::from_secs(10))?;
    // secure_delete: deleted content is overwritten with zeros, freed pages
    // included, so text deleted from the vault does not stay in the file.
    conn.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA foreign_keys=OFF;
         PRAGMA secure_delete=ON;",
    )?;
    fts::tokenizer::register(&conn).map_err(Error::Search)?;
    sql::register(&conn)?;
    Ok(conn)
}

/// The schema objects VaultDB creates, as `sqlite_master` lists them.
fn schema_objects(conn: &Connection) -> Result<Vec<(String, String, Option<String>)>> {
    let mut st = conn.prepare("SELECT type, name, sql FROM sqlite_master ORDER BY type, name")?;
    let rows = st
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
        .collect::<std::result::Result<_, _>>()?;
    Ok(rows)
}

/// Does `conn` hold exactly VaultDB's schema (no extra triggers, views or
/// tables, nothing altered)? Compared against a fresh in-memory copy.
fn schema_is_ours(conn: &Connection) -> Result<bool> {
    let fresh = Connection::open_in_memory()?;
    fts::tokenizer::register(&fresh).map_err(Error::Search)?;
    fresh.execute_batch(schema::SCHEMA)?;
    Ok(schema_objects(conn)? == schema_objects(&fresh)?)
}

/// An exclusive `flock` on `p`, created if missing (never through a
/// symlink), held until the file is dropped.
fn lock_file(p: &Path) -> Result<std::fs::File> {
    let file = lock_file_unlocked(p)?;
    file.lock().map_err(io(p))?;
    Ok(file)
}

/// The file for [`lock_file`], not yet locked.
fn lock_file_unlocked(p: &Path) -> Result<std::fs::File> {
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).truncate(false).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    opts.open(p).map_err(io(p))
}

fn is_symlink(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink())
}

fn meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| r.get(0))
        .ok()
}

fn json_of(conn: &Connection, v: ValueRef) -> Json {
    match v {
        ValueRef::Null => Json::Null,
        ValueRef::Integer(i) => Json::from(i),
        ValueRef::Real(f) => serde_json::Number::from_f64(f).map_or(Json::Null, Json::Number),
        ValueRef::Text(t) => Json::String(String::from_utf8_lossy(t).into_owned()),
        // Properties are stored as JSONB: give them back as JSON.
        ValueRef::Blob(b) => conn
            .query_row("SELECT json(?1)", [b], |r| r.get::<_, String>(0))
            .ok()
            .and_then(|s| serde_json::from_str(&s).ok())
            .unwrap_or_else(|| Json::String(format!("<{} bytes>", b.len()))),
    }
}

impl Index {
    /// Open (or create) the index of the vault at `root`.
    pub fn open(root: &Path, opts: Options) -> Result<Index> {
        let root = root.canonicalize().map_err(io(root))?;
        if !root.is_dir() {
            return Err(vaultdb_core::Error::NotADirectory(root.display().to_string()).into());
        }
        let path = opts
            .index_path
            .clone()
            .unwrap_or_else(|| root.join(".vaultdb").join("index.sqlite"));
        // Never follow a symlink planted at the index location.
        if opts.index_path.is_none() && is_symlink(&root.join(".vaultdb")) {
            return Err(Error::Unsafe(format!(
                "{} is a symbolic link",
                root.join(".vaultdb").display()
            )));
        }
        for suffix in OWN_SUFFIXES {
            let p = with_suffix(&path, suffix);
            if is_symlink(&p) {
                return Err(Error::Unsafe(format!("{} is a symbolic link", p.display())));
            }
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(io(dir))?;
        }
        loop {
            // One process at a time decides whether the index is current and
            // creates it if not. Without this, two processes opening a vault
            // with no index both create the schema (one fails).
            let creating = lock_file(&with_suffix(&path, ".lock"))?;
            let mut conn = match connect(&path) {
                // Not a database at all: nobody can be using it.
                Err(e) if not_a_database(&e) => {
                    remove_db(&path);
                    connect(&path)?
                }
                r => r?,
            };
            let has_meta: bool = conn.query_row(
                "SELECT count(*) FROM sqlite_master WHERE name = 'meta'",
                [],
                |r| r.get::<_, i64>(0),
            )? > 0;
            let current = !opts.rebuild
                && has_meta
                && meta(&conn, "schema").as_deref() == Some(schema::VERSION)
                && meta(&conn, "analyzer") == Some(schema::analyzer_version())
                && schema_is_ours(&conn)?;
            let index = |conn, rebuilt, rebuild| Index {
                conn,
                root: root.clone(),
                path: path.clone(),
                opts: opts.clone(),
                rebuilt,
                rebuild,
                syncs: 0,
                known: HashMap::new(),
                resolver: None,
                deferred: false,
            };
            if current {
                return Ok(index(conn, false, None));
            }
            let empty = conn.query_row("SELECT count(*) FROM sqlite_master", [], |r| {
                r.get::<_, i64>(0)
            })? == 0;
            if empty {
                create_schema(&mut conn, &root)?;
                return Ok(index(conn, true, None));
            }
            // Disposable (C1): start over rather than migrate, beside the
            // live index (see `Rebuild`).
            let lock_path = with_suffix(&path, ".rebuild.lock");
            let lock = lock_file_unlocked(&lock_path)?;
            match lock.try_lock() {
                Ok(()) => {}
                Err(std::fs::TryLockError::WouldBlock) => {
                    // Another process is rebuilding: wait for it, then
                    // look again.
                    drop((creating, conn));
                    lock.lock().map_err(io(&lock_path))?;
                    continue;
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(io(&lock_path)(e)),
            }
            let tmp = with_suffix(&path, ".rebuild");
            // Left by a rebuild that stopped half-way (it held the lock).
            remove_db(&tmp);
            let rebuild = Rebuild { tmp, _lock: lock };
            let mut fresh = connect(&rebuild.tmp)?;
            create_schema(&mut fresh, &root)?;
            return Ok(index(fresh, true, Some(rebuild)));
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Stop this connection's own checkpoints: a long-running process (the
    /// server) runs a [`Checkpointer`] instead, so that no write waits for
    /// one. Without it the log grows until the last connection closes.
    pub fn defer_checkpoints(&mut self) -> Result<()> {
        self.deferred = true;
        self.conn.execute_batch("PRAGMA wal_autocheckpoint=0")?;
        Ok(())
    }

    /// After a note was deleted for good: leave no readable copy of its
    /// text in the index files. The file overwrites deleted content
    /// (`secure_delete`), and `sections_fts` drops a row's terms at once
    /// (FTS5 `secure-delete`). Two copies remain, and this removes them:
    /// - `docs_fts` cannot drop terms at once (it stores no text, and FTS5
    ///   then only marks rows deleted), so its segments are merged into one
    ///   (`optimize`), which rewrites them without the deleted rows; its
    ///   cost grows with the vault (~0.2 s for 9 MB of terms, 800 notes);
    /// - the log can hold older copies of pages: it is copied into the
    ///   file and emptied (`TRUNCATE`), waiting for readers.
    ///
    /// `notes`: whether a note was deleted (else only the log is emptied).
    /// An error if readers kept the log from being emptied.
    pub fn scrub_deleted(&self, notes: bool) -> Result<()> {
        if notes {
            self.conn
                .execute_batch("INSERT INTO docs_fts(docs_fts) VALUES ('optimize')")?;
        }
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))?;
        if busy != 0 {
            return Err(Error::Busy(
                "the index's log, which may still hold deleted text, could not be \
                 emptied: readers kept it busy"
                    .into(),
            ));
        }
        Ok(())
    }

    /// Which folders are part of the vault.
    pub fn scan_options(&self) -> &ScanOptions {
        &self.opts.scan
    }

    /// Vault-relative paths of the index's own files, if it lives in the vault.
    fn own_files(&self) -> HashSet<String> {
        let mut s = HashSet::new();
        let dir = self.path.parent().and_then(|d| d.canonicalize().ok());
        if let (Some(dir), Some(name)) = (dir, self.path.file_name())
            && let Ok(rel) = dir.join(name).strip_prefix(&self.root)
        {
            let rel = rel.to_string_lossy().replace('\\', "/");
            for suffix in OWN_SUFFIXES {
                s.insert(format!("{rel}{suffix}"));
            }
        }
        s
    }

    /// Copy a rebuilt index over the live file and continue on it.
    fn finish_rebuild(&mut self) -> Result<()> {
        let mut live = connect(&self.path)?;
        {
            use rusqlite::backup::{Backup, StepResult};
            let backup = Backup::new(&self.conn, &mut live)?;
            let start = Instant::now();
            // All pages in one step: one write transaction on the live file.
            loop {
                match backup.step(-1)? {
                    StepResult::Done => break,
                    StepResult::More => {}
                    _ => {
                        if start.elapsed() > std::time::Duration::from_secs(30) {
                            return Err(Error::Unsafe(format!(
                                "{} stayed busy for 30 s; the rebuilt index was not copied in",
                                self.path.display()
                            )));
                        }
                        std::thread::sleep(std::time::Duration::from_millis(50));
                    }
                }
            }
        }
        self.conn = live;
        self.rebuild = None;
        if self.deferred {
            self.conn.execute_batch("PRAGMA wal_autocheckpoint=0")?;
        }
        Ok(())
    }

    /// Tell the next sync that the file at `rel` (vault-relative), as it is
    /// now, is at `revision`, so it need not read it: for files too large to
    /// hash on every write, whose revision the writer already checked. It
    /// applies only while the file keeps its current size and mtime.
    pub fn know_revision(&mut self, rel: &str, revision: &str) -> std::io::Result<()> {
        let md = std::fs::metadata(self.root.join(rel))?;
        let mtime_ns = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos() as i64);
        self.known
            .insert(rel.to_string(), (md.len(), mtime_ns, revision.to_string()));
        Ok(())
    }

    /// Bring the index up to date with the vault. With `full`, every file is
    /// hashed even when its size and mtime are unchanged.
    pub fn sync(&mut self, full: bool) -> Result<SyncReport> {
        let t0 = Instant::now();
        let scan = vaultdb_core::scan(&self.root, &self.opts.scan)?;
        let own = self.own_files();
        let files: Vec<FileEntry> = scan
            .files
            .into_iter()
            .filter(|f| !own.contains(&f.path))
            .collect();
        let mut report = SyncReport {
            errors: scan.errors,
            dirs: scan.dirs,
            ..Default::default()
        };

        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version = data_version(&tx)?;
        let known: HashMap<String, (i64, i64, String)> = {
            let mut st = tx.prepare("SELECT path, size, mtime_ns, revision FROM files_t")?;
            st.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, (r.get(1)?, r.get(2)?, r.get(3)?)))
            })?
            .collect::<std::result::Result<_, _>>()?
        };
        let present: HashSet<&str> = files.iter().map(|f| f.path.as_str()).collect();
        let mut resolver = Resolver::new(files.iter().map(|f| f.path.as_str()));
        let mut step = Step::new(meta(&tx, "last_sync").is_none());
        for (p, (_, _, rev)) in known.iter().filter(|(p, _)| !present.contains(p.as_str())) {
            step.remove(&tx, p, rev)?;
        }
        step.added = files
            .iter()
            .filter(|f| !known.contains_key(&f.path))
            .map(|f| f.path.clone())
            .collect();
        for f in &files {
            step.file(
                &tx,
                &self.root,
                f,
                known.get(&f.path),
                full,
                &mut self.known,
                &resolver,
                &mut report,
            )?;
        }
        self.known.clear();
        step.finish(&tx, &mut resolver, &mut report)?;
        report.files = files.len();
        report.documents = tx.query_row("SELECT count(*) FROM documents_t", [], |r| {
            r.get::<_, i64>(0)
        })? as usize;
        tx.commit()?;
        self.syncs += 1;
        self.resolver = Some((resolver, version));
        if self.rebuild.is_some() {
            self.finish_rebuild()?;
            self.resolver = None;
            // Others may have indexed newer changes into the live file
            // while this was built; catch up with them.
            let again = self.sync(false)?;
            report.errors.extend(again.errors);
            report.documents = again.documents;
        }
        report.elapsed_ms = t0.elapsed().as_millis();
        Ok(report)
    }

    /// Bring just these files (vault-relative) up to date: what a write
    /// changed, without walking the vault. A path that is no longer a file
    /// of the vault is removed from the index. Links elsewhere are
    /// re-resolved only when they could name a path added or removed.
    /// `files`, `documents` and `dirs` of the report are left empty. Falls
    /// back to [`Index::sync`] while the index is new or being rebuilt.
    pub fn sync_paths<S: AsRef<str>>(&mut self, paths: &[S]) -> Result<SyncReport> {
        if self.rebuild.is_some() || meta(&self.conn, "last_sync").is_none() {
            return self.sync(false);
        }
        let t0 = Instant::now();
        let own = self.own_files();
        let mut report = SyncReport::default();
        let mut entries: Vec<(String, Option<FileEntry>)> = Vec::new();
        let mut seen_paths = HashSet::new();
        for p in paths {
            let p = p.as_ref();
            if !seen_paths.insert(p) {
                continue;
            }
            let e = if own.contains(p) {
                None
            } else {
                vaultdb_core::stat_file(&self.root, p, &self.opts.scan).map_err(|e| {
                    vaultdb_core::Error::Io {
                        path: p.to_string(),
                        source: e,
                    }
                })?
            };
            entries.push((p.to_string(), e));
        }

        let tx = self
            .conn
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let version = data_version(&tx)?;
        let mut resolver = match self.resolver.take() {
            Some((r, v)) if v == version => r,
            // Another connection changed the index: read the paths again.
            _ => {
                let mut st = tx.prepare("SELECT path FROM files_t ORDER BY path")?;
                let paths: Vec<String> = st
                    .query_map([], |r| r.get(0))?
                    .collect::<std::result::Result<_, _>>()?;
                Resolver::new(paths.iter().map(String::as_str))
            }
        };
        let mut step = Step::new(false);
        let mut old: HashMap<String, (i64, i64, String)> = HashMap::new();
        {
            let mut st =
                tx.prepare_cached("SELECT size, mtime_ns, revision FROM files_t WHERE path = ?1")?;
            for (p, e) in &entries {
                let row: Option<(i64, i64, String)> = st
                    .query_row([p], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                    .optional()?;
                match (row, e) {
                    (Some((_, _, rev)), None) => step.remove(&tx, p, &rev)?,
                    (None, Some(_)) => step.added.push(p.clone()),
                    (Some(r), Some(_)) => {
                        old.insert(p.clone(), r);
                    }
                    (None, None) => {}
                }
            }
        }
        for p in step.removed_paths() {
            resolver.remove(&p);
        }
        for p in &step.added {
            resolver.add(p);
        }
        for (p, e) in &entries {
            if let Some(f) = e {
                step.file(
                    &tx,
                    &self.root,
                    f,
                    old.get(p),
                    false,
                    &mut self.known,
                    &resolver,
                    &mut report,
                )?;
            }
        }
        step.finish(&tx, &mut resolver, &mut report)?;
        tx.commit()?;
        self.syncs += 1;
        self.resolver = Some((resolver, version));
        report.elapsed_ms = t0.elapsed().as_millis();
        Ok(report)
    }

    /// How many syncs this `Index` has completed.
    pub fn syncs(&self) -> u64 {
        self.syncs
    }

    /// Record writes VaultDB is about to make (see [`changes`]). Returns the
    /// rows to pass to [`Index::forget`] if they do not happen.
    pub fn expect(&self, intents: &[Intent]) -> Result<Vec<i64>> {
        changes::expect(&self.conn, intents)
    }

    /// Withdraw intents whose write did not happen.
    pub fn forget(&self, ids: &[i64]) -> Result<()> {
        changes::forget(&self.conn, ids)
    }

    /// Changes after the cursor `since` (see [`changes`]).
    pub fn changes(
        &self,
        since: Option<&str>,
        folder: Option<&str>,
        limit: usize,
    ) -> Result<Changes> {
        changes::read(&self.conn, since, folder, limit)
    }

    /// Run a VaultDB SQL query (read-only), returning at most `limit` rows.
    pub fn query(&self, vaultdb_sql: &str, limit: usize) -> Result<QueryResult> {
        self.query_with(vaultdb_sql, &Params::None, limit)
    }

    /// [`Index::query`] with values for the query's placeholders (`?`,
    /// `:name`): see [`sql::params`].
    pub fn query_with(
        &self,
        vaultdb_sql: &str,
        params: &Params,
        limit: usize,
    ) -> Result<QueryResult> {
        let sql = sql::rewrite_with(vaultdb_sql, params).map_err(Error::Query)?;
        let mut st = self
            .conn
            .prepare(&sql)
            .map_err(|e| Error::Query(e.to_string()))?;
        if !st.readonly() {
            return Err(Error::Query("only read-only queries are allowed".into()));
        }
        let columns: Vec<String> = st.column_names().map(String::from).collect();
        let n = columns.len();
        let mut rows = Vec::new();
        let mut truncated = false;
        let mut it = st.query([]).map_err(|e| Error::Query(e.to_string()))?;
        while let Some(r) = it.next().map_err(|e| Error::Query(e.to_string()))? {
            if rows.len() == limit {
                truncated = true;
                break;
            }
            rows.push(
                (0..n)
                    .map(|i| r.get_ref(i).map_or(Json::Null, |v| json_of(&self.conn, v)))
                    .collect(),
            );
        }
        Ok(QueryResult {
            columns,
            rows,
            truncated,
        })
    }

    /// The SQL a VaultDB query becomes (for `--explain`), with the values
    /// of its placeholders as literals.
    pub fn rewrite(&self, vaultdb_sql: &str, params: &Params) -> Result<String> {
        sql::rewrite_with(vaultdb_sql, params).map_err(Error::Query)
    }

    /// Full-text search. `filter` is a VaultDB SQL condition on documents,
    /// e.g. `type = 'essay' AND folder = 'essays'`. With [`Match::All`], when
    /// no note matches every group of the query, the result explains why and
    /// holds the closest notes, marked partial.
    pub fn search(
        &self,
        query: &str,
        filter: Option<&str>,
        limit: usize,
        mode: Match,
    ) -> Result<SearchResult> {
        self.search_with(query, filter, &Params::None, limit, mode)
    }

    /// [`Index::search`] with values for the placeholders of `filter`.
    pub fn search_with(
        &self,
        query: &str,
        filter: Option<&str>,
        params: &Params,
        limit: usize,
        mode: Match,
    ) -> Result<SearchResult> {
        let restrict = match filter {
            Some(f) => Some(
                sql::rewrite_with(&format!("SELECT path FROM documents WHERE {f}"), params)
                    .map_err(Error::Query)?,
            ),
            None if !params.is_empty() => {
                return Err(Error::Query(
                    "params were given, but there is no `where` condition to use them".into(),
                ));
            }
            None => None,
        };
        fts::search(&self.conn, query, restrict.as_deref(), limit, mode).map_err(Error::Search)
    }

    pub fn overview(&self, max_properties: usize) -> Result<Overview> {
        let c = &self.conn;
        let count = |sql: &str| c.query_row(sql, [], |r| r.get::<_, i64>(0));
        let pairs = |sql: &str| -> Result<Vec<(String, i64)>> {
            let mut st = c.prepare(sql)?;
            let v = st
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<std::result::Result<_, _>>()?;
            Ok(v)
        };
        let keys: Vec<(String, i64, String)> = {
            let mut st = c.prepare(
                "SELECT key, count(DISTINCT doc_id), group_concat(DISTINCT kind) FROM property_rows
                 WHERE idx IS NULL GROUP BY key ORDER BY 2 DESC, 1",
            )?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<std::result::Result<_, _>>()?
        };
        let mut ex = c.prepare(
            "SELECT value FROM property_rows WHERE key = ?1 AND kind = 'text' AND value <> ''
             GROUP BY value ORDER BY count(*) DESC, value LIMIT 3",
        )?;
        let mut properties = Vec::new();
        for (key, notes, kinds) in keys.iter().take(max_properties) {
            let examples = ex
                .query_map([key], |r| r.get::<_, String>(0))?
                .map(|v| {
                    v.map(|v| {
                        let v = v.replace('\n', " ");
                        if v.chars().count() > 40 {
                            format!("{}…", v.chars().take(39).collect::<String>())
                        } else {
                            v
                        }
                    })
                })
                .collect::<std::result::Result<_, _>>()?;
            properties.push(PropertyStat {
                key: key.clone(),
                notes: *notes,
                kinds: kinds.split(',').map(String::from).collect(),
                examples,
            });
        }
        Ok(Overview {
            documents: count("SELECT count(*) FROM documents_t")?,
            files: count("SELECT count(*) FROM files_t")?,
            folders: pairs(
                "SELECT folder, count(*) FROM documents_t GROUP BY folder ORDER BY 2 DESC, 1 LIMIT 30",
            )?,
            more_properties: keys.len().saturating_sub(max_properties) as i64,
            properties,
            tags: pairs(
                "SELECT lower(tag), count(DISTINCT doc_id) FROM tag_rows GROUP BY lower(tag) ORDER BY 2 DESC, 1 LIMIT 30",
            )?,
        })
    }

    pub fn info(&self) -> Result<Info> {
        let count = |sql: &str| self.conn.query_row(sql, [], |r| r.get::<_, i64>(0));
        Ok(Info {
            vault: self.root.clone(),
            index: self.path.clone(),
            schema: meta(&self.conn, "schema").unwrap_or_default(),
            analyzer: meta(&self.conn, "analyzer").unwrap_or_default(),
            files: count("SELECT count(*) FROM files_t")?,
            documents: count("SELECT count(*) FROM documents_t")?,
            fm_errors: count("SELECT count(*) FROM documents_t WHERE fm_status = 'error'")?,
            links: count("SELECT count(*) FROM link_rows WHERE external = 0")?,
            unresolved_links: count(
                "SELECT count(*) FROM link_rows WHERE status IN ('unresolved', 'ambiguous')",
            )?,
            conflicts: count("SELECT count(*) FROM conflicts")?,
            last_sync: self
                .conn
                .query_row("SELECT value FROM meta WHERE key = 'last_sync'", [], |r| {
                    r.get(0)
                })
                .optional()?,
        })
    }
}

fn delete_document(tx: &Connection, path: &str) -> Result<()> {
    let id: Option<i64> = tx
        .query_row("SELECT id FROM documents_t WHERE path = ?1", [path], |r| {
            r.get(0)
        })
        .optional()?;
    let Some(id) = id else { return Ok(()) };
    tx.execute("DELETE FROM docs_fts WHERE rowid = ?1", [id])?;
    tx.execute(
        "DELETE FROM sections_fts WHERE rowid IN (SELECT id FROM sections_t WHERE doc_id = ?1)",
        [id],
    )?;
    for t in [
        "property_rows",
        "sections_t",
        "link_rows",
        "tag_rows",
        "task_rows",
    ] {
        tx.execute(&format!("DELETE FROM {t} WHERE doc_id = ?1"), [id])?;
    }
    tx.execute("DELETE FROM documents_t WHERE id = ?1", [id])?;
    Ok(())
}

fn index_document(
    tx: &Connection,
    path: &str,
    folder: &str,
    name: &str,
    text: &str,
    resolver: &Resolver,
) -> Result<()> {
    delete_document(tx, path)?;
    let note = parse_note(text);
    let basename = name.rsplit_once('.').map_or(name, |(b, _)| b);
    tx.execute(
        "INSERT INTO documents_t (path, folder, basename, fm_status, fm_error, props, body_line, lines)
         VALUES (?1, ?2, ?3, ?4, ?5, jsonb(?6), ?7, ?8)",
        params![path, folder, basename, note.fm_status, note.fm_error, note.props.to_string(), note.body_line as i64, note.lines as i64],
    )?;
    let id = tx.last_insert_rowid();
    {
        let mut st = tx.prepare_cached("INSERT INTO property_rows VALUES (?1, ?2, ?3, ?4, ?5)")?;
        for r in &note.prop_rows {
            st.execute(params![id, r.key, r.idx, r.value, r.kind])?;
        }
        let mut st = tx.prepare_cached(
            "INSERT INTO sections_t (doc_id, heading, level, line_start, line_end) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        let mut fts = tx.prepare_cached(
            "INSERT INTO sections_fts (rowid, heading, body) VALUES (?1, ?2, ?3)",
        )?;
        for s in &note.sections {
            st.execute(params![
                id,
                s.heading,
                s.level,
                s.line_start as i64,
                s.line_end as i64
            ])?;
            fts.execute(params![tx.last_insert_rowid(), s.heading, s.text])?;
        }
        let mut st = tx.prepare_cached(
            "INSERT INTO link_rows (doc_id, line, kind, embed, target, subpath, display, external, resolved, status, target_key)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        )?;
        for l in &note.links {
            let res = resolver.resolve(path, l);
            st.execute(params![
                id,
                l.line as i64,
                l.kind.as_str(),
                l.embed,
                l.target,
                l.subpath,
                l.display,
                l.external,
                res.path(),
                res.status(),
                vaultdb_core::link_key(path, l)
            ])?;
        }
        let mut st = tx.prepare_cached("INSERT INTO tag_rows VALUES (?1, ?2, ?3, ?4)")?;
        for t in &note.tags {
            let src = match t.source {
                vaultdb_core::TagSource::Frontmatter => "frontmatter",
                vaultdb_core::TagSource::Inline => "inline",
            };
            st.execute(params![id, t.tag, src, t.line as i64])?;
        }
        let mut st = tx.prepare_cached("INSERT INTO task_rows VALUES (?1, ?2, ?3, ?4)")?;
        for t in &note.tasks {
            st.execute(params![id, t.line as i64, t.status.to_string(), t.text])?;
        }
    }
    tx.execute(
        "INSERT INTO docs_fts (rowid, title, props, body) VALUES (?1, ?2, ?3, ?4)",
        params![id, basename, note.props_text, note.body],
    )?;
    Ok(())
}

/// id, source path, kind, target, subpath, embed, external
/// The connection's `PRAGMA data_version`: it changes when another
/// connection commits to the index.
fn data_version(conn: &Connection) -> Result<i64> {
    Ok(conn.query_row("PRAGMA data_version", [], |r| r.get(0))?)
}

/// What one sync does to the index, shared by [`Index::sync`] and
/// [`Index::sync_paths`].
struct Step {
    seen: changes::Seen,
    baseline: bool,
    /// Paths new to the index.
    added: Vec<String>,
    /// Documents indexed in this sync: their links are already resolved.
    reindexed: HashSet<String>,
}

impl Step {
    fn new(baseline: bool) -> Self {
        Step {
            seen: changes::Seen::default(),
            baseline,
            added: Vec::new(),
            reindexed: HashSet::new(),
        }
    }

    fn removed_paths(&self) -> Vec<String> {
        self.seen.removed.iter().map(|(p, _)| p.clone()).collect()
    }

    /// A file that is gone.
    fn remove(&mut self, tx: &Connection, path: &str, rev: &str) -> Result<()> {
        delete_document(tx, path)?;
        tx.execute("DELETE FROM files_t WHERE path = ?1", [path])?;
        self.seen.removed.push((path.to_string(), rev.to_string()));
        Ok(())
    }

    /// A file that is there: index it unless its size and mtime say it is
    /// unchanged (with `full`, always read it).
    #[allow(clippy::too_many_arguments)]
    fn file(
        &mut self,
        tx: &Connection,
        root: &Path,
        f: &FileEntry,
        old: Option<&(i64, i64, String)>,
        full: bool,
        known_revs: &mut HashMap<String, (u64, i64, String)>,
        resolver: &Resolver,
        report: &mut SyncReport,
    ) -> Result<()> {
        if !full
            && old.is_some_and(|(size, mtime, _)| *size == f.size as i64 && *mtime == f.mtime_ns)
        {
            return Ok(());
        }
        let abs = root.join(&f.path);
        let doc = f.is_markdown() && !is_conflict_copy(&f.path);
        // Markdown is read whole (it is parsed anyway); other files streamed.
        let (rev, content) = if doc {
            match std::fs::read(&abs) {
                Ok(bytes) => (revision(&bytes), Some(bytes)),
                Err(e) => {
                    report.errors.push(format!("{}: {e}", f.path));
                    return Ok(());
                }
            }
        } else if let Some((_, _, r)) = known_revs
            .remove(&f.path)
            .filter(|(size, mtime, _)| *size == f.size && *mtime == f.mtime_ns)
        {
            (r, None)
        } else {
            match vaultdb_core::file_revision(&abs) {
                Ok(r) => (r, None),
                Err(e) => {
                    report.errors.push(e.to_string());
                    return Ok(());
                }
            }
        };
        let (folder, name) = f.path.rsplit_once('/').unwrap_or(("", &f.path));
        let ext = name.rsplit_once('.').map_or("", |(_, e)| e).to_lowercase();
        tx.execute(
            "INSERT INTO files_t VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(path) DO UPDATE SET size = ?5, mtime_ns = ?6, revision = ?7",
            params![f.path, folder, name, ext, f.size as i64, f.mtime_ns, rev],
        )?;
        if old.is_some_and(|(_, _, r)| *r == rev) {
            report.touched += 1;
            return Ok(());
        }
        match old {
            Some((_, _, before)) => {
                report.updated += 1;
                self.seen
                    .modified
                    .push((f.path.clone(), before.clone(), rev.clone()));
            }
            None => {
                report.added += 1;
                self.seen.created.push((f.path.clone(), rev.clone()));
            }
        }
        if let Some(bytes) = content {
            let text = String::from_utf8_lossy(&bytes);
            index_document(tx, &f.path, folder, name, &text, resolver)?;
            self.reindexed.insert(f.path.clone());
        }
        Ok(())
    }

    /// Re-resolve links that may name a path added or removed, record the
    /// changes, and stamp the sync.
    fn finish(
        self,
        tx: &Connection,
        resolver: &mut Resolver,
        report: &mut SyncReport,
    ) -> Result<()> {
        report.removed += self.seen.removed.len();
        let mut keys: HashSet<String> = HashSet::new();
        for p in self
            .added
            .iter()
            .chain(self.seen.removed.iter().map(|(p, _)| p))
        {
            keys.extend(vaultdb_core::path_keys(p));
        }
        if !keys.is_empty() {
            resolve_links(tx, resolver, &self.reindexed, &keys)?;
        }
        changes::record(tx, self.seen, self.baseline)?;
        tx.execute(
            "INSERT INTO meta VALUES ('last_sync', strftime('%Y-%m-%dT%H:%M:%SZ', 'now'))
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            [],
        )?;
        Ok(())
    }
}

type LinkRow = (
    i64,
    String,
    String,
    String,
    Option<String>,
    bool,
    bool,
    Option<String>,
    String,
);

/// Above this many keys, every link is checked rather than looked up by key.
const KEYED_LINKS_MAX: usize = 500;

/// Re-resolve the links, outside the documents just indexed, that may name
/// a path with one of `keys` (a link can only resolve to a path with its
/// key, `vaultdb_core::link_key`), writing only those whose resolution
/// changed.
fn resolve_links(
    tx: &Connection,
    resolver: &Resolver,
    fresh: &HashSet<String>,
    keys: &HashSet<String>,
) -> Result<()> {
    let select = "SELECT l.id, d.path, l.kind, l.target, l.subpath, l.embed, l.external,
                         l.resolved, l.status
                  FROM link_rows l JOIN documents_t d ON d.id = l.doc_id";
    let row = |r: &rusqlite::Row| -> rusqlite::Result<LinkRow> {
        Ok((
            r.get(0)?,
            r.get(1)?,
            r.get(2)?,
            r.get(3)?,
            r.get(4)?,
            r.get(5)?,
            r.get(6)?,
            r.get(7)?,
            r.get(8)?,
        ))
    };
    let rows: Vec<LinkRow> = if keys.len() > KEYED_LINKS_MAX {
        tx.prepare(select)?
            .query_map([], row)?
            .collect::<std::result::Result<_, _>>()?
    } else {
        let mut st = tx.prepare_cached(&format!("{select} WHERE l.target_key = ?1"))?;
        let mut rows = Vec::new();
        for k in keys {
            for r in st.query_map([k], row)? {
                rows.push(r?);
            }
        }
        rows
    };
    let mut up =
        tx.prepare_cached("UPDATE link_rows SET resolved = ?2, status = ?3 WHERE id = ?1")?;
    for (id, path, kind, target, subpath, embed, external, resolved, status) in rows {
        if fresh.contains(&path) {
            continue;
        }
        let kind = match kind.as_str() {
            "wikilink" => vaultdb_core::LinkKind::Wikilink,
            "property" => vaultdb_core::LinkKind::Property,
            _ => vaultdb_core::LinkKind::Markdown,
        };
        let link = vaultdb_core::Link {
            line: 0,
            kind,
            embed,
            target,
            subpath,
            display: None,
            external,
            span: 0..0,
        };
        let res = resolver.resolve(&path, &link);
        if res.path() == resolved.as_deref() && res.status() == status {
            continue;
        }
        up.execute(params![id, res.path(), res.status()])?;
    }
    Ok(())
}
