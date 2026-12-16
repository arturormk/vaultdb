//! VaultDB's engine: the one API every interface uses (CLI now; HTTP and MCP
//! next, C19). It owns the index and performs writes:
//!
//! - reads come from the files themselves, with their current revision;
//! - every write verifies a revision (C12): the caller's `expected` one, or for
//!   targeted property edits the one just read, so an external save between
//!   that read and the write is never overwritten (D4);
//! - a write returns only after the index reflects it (read-your-writes), and a
//!   write that did not happen is never reported as done (C14).

mod attach;
mod batch;
mod grep;
mod media;
mod relocate;

use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::{Duration, Instant};

pub use attach::{
    Attached, Embed, FileInfo, MAX_ATTACHMENT, MAX_UPLOAD, Replaced, Staged, check_type,
};
pub use batch::{Batched, FileDone, MAX_STEPS, Step, StepDone};
pub use grep::{GrepHit, GrepOptions, GrepResult};
pub use media::{FileBytes, FileRef, IMAGE_SIZES, OpenFile, ScaledImage, image_size, mime_type};
pub use relocate::{Deleted, Mention, MoveOptions, Moved, NoteLinks, TRASH};
use serde_json::Value as Json;
pub use vaultdb_core::relink::Change as LinkChange;
use vaultdb_index::{Index, Info, Intent, QueryResult, SyncReport};
use vaultdb_write::{Outcome, VaultLock};

pub use vaultdb_core::body::{BodyEdit, LineRange, Target};
pub use vaultdb_index::{Change, Changes, Group, Hit, Match, Options, Params, SearchResult};
pub use vaultdb_write::copies::Holds;
pub use vaultdb_write::{Op, Value, yaml_value};

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(
        "invalid path {0:?}: use a vault-relative path to a Markdown note, like \"Folder/Note.md\""
    )]
    InvalidPath(String),
    #[error("{0:?} is outside the vault, or reached through a symbolic link")]
    OutsideVault(String),
    #[error(
        "{0:?} is inside a folder that is not part of the vault (hidden folders must be on the include list)"
    )]
    Protected(String),
    #[error("no such file: {0:?}")]
    NotFound(String),
    #[error("already exists: {0:?}")]
    AlreadyExists(String),
    #[error(
        "{0:?} is not a text file (an image, PDF or other binary): replace it with replace_file, move it with move_note, delete it with delete_note"
    )]
    NotText(String),
    #[error("grep: {0}")]
    BadPattern(String),
    #[error("cannot edit {path:?}: {reason}")]
    Edit { path: String, reason: String },
    #[error(
        "conflict: {path:?} is not at the expected revision (expected {expected}, current {}); nothing was written{}",
        current.as_deref().unwrap_or("none: the file is gone"),
        proposal.as_ref().map(|p| format!("; your version is kept in {p:?}")).unwrap_or_default()
    )]
    Conflict {
        path: String,
        expected: String,
        current: Option<String>,
        /// Conflict copy holding the proposed content, if one was made.
        proposal: Option<String>,
    },
    /// A read pinned to a revision the file is no longer at.
    #[error("{path:?} changed: it is no longer at revision {expected} (now {current})")]
    Changed {
        path: String,
        expected: String,
        current: String,
    },
    #[error(
        "cannot move {path:?}: {} link(s) to it could not be rewritten exactly, so nothing was changed:\n{}\nChange or remove these links first (edit_body), or move anyway with allow_unfixed_links (they will then point nowhere).",
        links.len(),
        links.join("\n")
    )]
    LinksNotUpdated { path: String, links: Vec<String> },
    /// A scaled image was asked for a file that is not an image.
    #[error("{path:?} is {mime}, not an image, so it has no scaled version: fetch it without size")]
    NotAnImage { path: String, mime: String },
    #[error("{0}")]
    Interrupted(String),
    /// A request that cannot be done as asked; the message says why.
    #[error("{0}")]
    Refused(String),
    #[error("busy: {0}")]
    Busy(String),
    /// A step of a batch failed, so nothing was changed.
    #[error("step {} ({path:?}) failed, so nothing was changed: {source}", index + 1)]
    Step {
        /// 0-based.
        index: usize,
        path: String,
        source: Box<Error>,
    },
    #[error("{path}: {source}")]
    Io {
        path: String,
        #[source]
        source: io::Error,
    },
    #[error(transparent)]
    Index(#[from] vaultdb_index::Error),
}

pub type Result<T> = std::result::Result<T, Error>;

/// A document as it is on disk now.
#[derive(Debug, Clone, PartialEq)]
pub struct Document {
    pub path: String,
    pub revision: String,
    pub content: String,
    /// Frontmatter properties (scalars as text), parsed from `content`.
    pub props: Json,
    pub fm_status: &'static str,
    /// Byte offset of the body: the text after the frontmatter (0 when there is
    /// none, or when it cannot be parsed).
    pub body_start: usize,
    /// 1-based line where the body starts.
    pub body_line: usize,
}

impl Document {
    /// The text after the frontmatter.
    pub fn body(&self) -> &str {
        &self.content[self.body_start..]
    }
}

/// What a body edit did besides the write.
#[derive(Debug, Clone, PartialEq)]
pub struct BodyReport {
    /// Lines each edit wrote in the new revision, in the order given.
    pub ranges: Vec<LineRange>,
    /// Advice: edits that a more specific edit does more safely.
    pub hints: Vec<String>,
}

/// The result of a write that happened.
#[derive(Debug, Clone, PartialEq)]
pub struct Written {
    pub path: String,
    /// Revision now on disk.
    pub revision: String,
    /// Revision replaced; `None` for a new file.
    pub previous: Option<String>,
    /// False when the edit produced identical content (nothing was written).
    pub changed: bool,
    /// A late external write to the replaced file, kept as a conflict copy.
    pub preserved: Option<String>,
    /// The filesystem lacked `RENAME_EXCHANGE`; the weaker checked rename was used.
    pub fallback: bool,
    /// The write happened but refreshing the index failed (it will catch up
    /// on the next sync).
    pub index_warning: Option<String>,
}

/// A conflict copy VaultDB made: a version kept beside the file it belongs
/// to (`Name.conflict.<UTC>.md`) rather than lost.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConflictCopy {
    /// Vault-relative.
    pub path: String,
    pub holds: Holds,
}

const LOCK_TIMEOUT: Duration = Duration::from_secs(10);

pub struct Vault {
    index: Index,
    root: PathBuf,
    /// When cached scaled images were last pruned.
    pruned: Option<Instant>,
}

/// How often [`Vault::sync`] prunes cached scaled images.
const PRUNE_EVERY: Duration = Duration::from_secs(600);

fn io_err(path: &str) -> impl FnOnce(io::Error) -> Error + '_ {
    move |source| Error::Io {
        path: path.to_string(),
        source,
    }
}

impl Vault {
    /// Open a vault and its index. Call [`Vault::sync`] to bring the index up to date.
    pub fn open(root: &Path, opts: Options) -> Result<Vault> {
        let index = Index::open(root, opts)?;
        let root = index.root().to_path_buf();
        let v = Vault {
            index,
            root,
            pruned: None,
        };
        // Put back what an interrupted change left, before anything reads
        // the vault (if another process holds the lock, it does this itself).
        let pending = vaultdb_write::txn::txn_dir(&v.root.join(".vaultdb"));
        if std::fs::read_dir(&pending).is_ok_and(|mut d| d.next().is_some())
            && let Ok(lock) = VaultLock::acquire(&v.root.join(".vaultdb"), Duration::ZERO)
        {
            relocate::recover(&v, &lock)?;
        }
        Ok(v)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn index(&self) -> &Index {
        &self.index
    }

    /// Bring the index up to date. Now and then (and on a full sync) this
    /// also prunes cached scaled images of files that changed or went away.
    pub fn sync(&mut self, full: bool) -> Result<SyncReport> {
        let report = self.index.sync(full)?;
        if full || self.pruned.is_none_or(|t| t.elapsed() >= PRUNE_EVERY) {
            self.pruned = Some(Instant::now());
            // The cache is disposable: a failed prune is retried next time.
            let _ = self.prune_images();
            self.prune_uploads();
        }
        Ok(report)
    }

    /// Leave the index's checkpoints to a [`vaultdb_index::Checkpointer`] on
    /// another thread, so writes never wait for one; returns the index
    /// file's path for it.
    pub fn defer_checkpoints(&mut self) -> Result<PathBuf> {
        self.index.defer_checkpoints()?;
        Ok(self.index.path().to_path_buf())
    }

    /// Bring just these files (vault-relative) up to date, without walking
    /// the vault: see [`Index::sync_paths`].
    pub fn sync_paths<S: AsRef<str>>(&mut self, paths: &[S]) -> Result<SyncReport> {
        Ok(self.index.sync_paths(paths)?)
    }

    pub fn query(&self, sql: &str, limit: usize) -> Result<QueryResult> {
        Ok(self.index.query(sql, limit)?)
    }

    /// Changes after the cursor `since`, in `folder` (D31). Reads the log as
    /// the last sync left it: sync first to include changes not yet seen.
    pub fn changes(
        &self,
        since: Option<&str>,
        folder: Option<&str>,
        limit: usize,
    ) -> Result<Changes> {
        Ok(self.index.changes(since, folder, limit)?)
    }

    /// How many syncs this vault's index has completed (any change to the
    /// log comes with one).
    pub fn syncs(&self) -> u64 {
        self.index.syncs()
    }

    /// Announce writes to the change log, so they are recorded as
    /// VaultDB's. A failure here only loses that label, never the write.
    fn expect(&self, intents: &[Intent]) -> Vec<i64> {
        self.index.expect(intents).unwrap_or_default()
    }

    fn forget(&self, ids: &[i64]) {
        let _ = self.index.forget(ids);
    }

    /// A query with values for its placeholders (`?`, `:name`), kept apart
    /// from the SQL text.
    pub fn query_with(&self, sql: &str, params: &Params, limit: usize) -> Result<QueryResult> {
        Ok(self.index.query_with(sql, params, limit)?)
    }

    pub fn search(
        &self,
        query: &str,
        filter: Option<&str>,
        limit: usize,
        mode: Match,
    ) -> Result<SearchResult> {
        Ok(self.index.search(query, filter, limit, mode)?)
    }

    /// [`Vault::search`] with values for the placeholders of `filter`.
    pub fn search_with(
        &self,
        query: &str,
        filter: Option<&str>,
        params: &Params,
        limit: usize,
        mode: Match,
    ) -> Result<SearchResult> {
        Ok(self.index.search_with(query, filter, params, limit, mode)?)
    }

    pub fn overview(&self, max_properties: usize) -> Result<vaultdb_index::Overview> {
        Ok(self.index.overview(max_properties)?)
    }

    pub fn info(&self) -> Result<Info> {
        Ok(self.index.info()?)
    }

    /// Exact-substring or regular-expression search over the vault's notes,
    /// read from disk (the index only lists them and applies `filter`).
    pub fn grep(&self, o: &GrepOptions) -> Result<GrepResult> {
        let re = grep::compile(o).map_err(Error::BadPattern)?;
        let sql = match o.filter {
            Some(f) => format!("SELECT path FROM documents WHERE {f} ORDER BY path"),
            None => "SELECT path FROM documents ORDER BY path".to_string(),
        };
        let none = Params::None;
        let params = o.params.unwrap_or(&none);
        if o.filter.is_none() && !params.is_empty() {
            return Err(vaultdb_index::Error::Query(
                "params were given, but there is no `where` condition to use them".into(),
            )
            .into());
        }
        let paths = self.index.query_with(&sql, params, usize::MAX)?;
        let mut r = GrepResult::default();
        for row in &paths.rows {
            let Some(rel) = row.first().and_then(Json::as_str) else {
                continue;
            };
            // Same checks as `read`; a note gone since the last sync, too
            // large, or not UTF-8 is skipped.
            let Ok(full) = self.resolve(rel, true) else {
                continue;
            };
            if std::fs::metadata(&full).map_or(true, |m| m.len() > grep::MAX_FILE) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&full) else {
                continue;
            };
            r.notes_searched += 1;
            let room = o.limit.saturating_sub(r.hits.len());
            let n = grep::scan(&re, rel, &content, o.context, room, &mut r.hits);
            if n > 0 {
                r.notes += 1;
                r.matches += n;
            }
        }
        r.truncated = r.matches > r.hits.len();
        Ok(r)
    }

    /// Check a vault-relative path and return the absolute one. The file may
    /// not exist yet; every existing ancestor must resolve inside the vault and
    /// the file itself must not be a symbolic link.
    fn resolve(&self, rel: &str, markdown_only: bool) -> Result<PathBuf> {
        let p = Path::new(rel);
        if rel.is_empty()
            || rel.contains('\\')
            || p.components().any(|c| !matches!(c, Component::Normal(_)))
        {
            return Err(Error::InvalidPath(rel.to_string()));
        }
        if markdown_only
            && !rel
                .rsplit_once('.')
                .is_some_and(|(_, e)| e.eq_ignore_ascii_case("md"))
        {
            return Err(Error::InvalidPath(rel.to_string()));
        }
        // Only into folders that are part of the vault: never `.vaultdb`, and
        // never a hidden folder that is not on the include list (D6).
        if !self.index.scan_options().includes_path(rel) {
            return Err(Error::Protected(rel.to_string()));
        }
        let full = self.root.join(p);
        if std::fs::symlink_metadata(&full).is_ok_and(|m| m.file_type().is_symlink()) {
            return Err(Error::OutsideVault(rel.to_string()));
        }
        let mut ancestor = full.parent();
        while let Some(a) = ancestor {
            if a.exists() {
                let c = a.canonicalize().map_err(io_err(rel))?;
                if !c.starts_with(&self.root) {
                    return Err(Error::OutsideVault(rel.to_string()));
                }
                break;
            }
            ancestor = a.parent();
        }
        Ok(full)
    }

    /// Take the vault write lock, then finish or undo any change a stopped
    /// VaultDB process left half done (spike 4's recovery).
    fn lock(&self) -> Result<VaultLock> {
        let lock = VaultLock::acquire(&self.root.join(".vaultdb"), LOCK_TIMEOUT).map_err(|e| {
            match e.kind() {
                io::ErrorKind::WouldBlock => Error::Busy(e.to_string()),
                _ => Error::Io {
                    path: ".vaultdb/locks/write.lock".into(),
                    source: e,
                },
            }
        })?;
        relocate::recover(self, &lock)?;
        Ok(lock)
    }

    /// The conflict copies made since the last call (none are lost: every
    /// copy VaultDB makes is noted, on the thread that made it). Take them
    /// before a call to start empty, and after it to report them.
    pub fn take_conflict_copies(&self) -> Vec<ConflictCopy> {
        vaultdb_write::copies::take()
            .into_iter()
            .map(|(p, holds)| ConflictCopy {
                path: self.rel_of(&p),
                holds,
            })
            .collect()
    }

    fn rel_of(&self, p: &Path) -> String {
        p.strip_prefix(&self.root)
            .unwrap_or(p)
            .to_string_lossy()
            .into_owned()
    }

    /// Read a file of the vault (any UTF-8 text file, not only notes).
    pub fn read(&self, rel: &str) -> Result<Document> {
        let full = self.resolve(rel, false)?;
        let (bytes, revision) = vaultdb_write::fsx::read_rev(&full)
            .map_err(io_err(rel))?
            .ok_or_else(|| Error::NotFound(rel.to_string()))?;
        if attach::known_binary(rel, &bytes) {
            return Err(Error::NotText(rel.to_string()));
        }
        let content = String::from_utf8(bytes).map_err(|_| Error::NotText(rel.to_string()))?;
        let note = vaultdb_core::parse_note(&content);
        Ok(Document {
            path: rel.to_string(),
            revision,
            props: note.props,
            fm_status: note.fm_status,
            body_start: content.len() - note.body.len(),
            body_line: note.body_line,
            content,
        })
    }

    /// Apply property edits to a note (D1: targeted, lossless, verified). With
    /// `expected`, the note must be at that revision; without, the edits apply
    /// to the content just read.
    pub fn edit(&mut self, rel: &str, ops: &[Op], expected: Option<&str>) -> Result<Written> {
        self.modify(rel, expected, |text| {
            vaultdb_write::edit_all(text, ops)
                .map(|t| (t, ()))
                .map_err(|e| e.to_string())
        })
        .map(|(w, ())| w)
    }

    /// Edit a note's body (§17): tasks, sections, exact text. Every edit
    /// addresses the note as it is at `expected`; the result is checked before
    /// it is written (see [`vaultdb_core::body`]).
    pub fn edit_body(
        &mut self,
        rel: &str,
        edits: &[BodyEdit],
        expected: Option<&str>,
    ) -> Result<(Written, BodyReport)> {
        self.modify(rel, expected, |text| {
            vaultdb_core::body::apply(text, edits)
                .map(|a| {
                    let report = BodyReport {
                        ranges: a.ranges,
                        hints: a.hints,
                    };
                    (a.content, report)
                })
                .map_err(|e| e.to_string())
        })
    }

    /// Read a note under the vault lock, check its revision, transform it, and
    /// replace it verified (D4). A transform that changes nothing writes nothing.
    fn modify<T>(
        &mut self,
        rel: &str,
        expected: Option<&str>,
        f: impl FnOnce(&str) -> std::result::Result<(String, T), String>,
    ) -> Result<(Written, T)> {
        let full = self.resolve(rel, true)?;
        let _lock = self.lock()?;
        let (bytes, current) = vaultdb_write::fsx::read_rev(&full)
            .map_err(io_err(rel))?
            .ok_or_else(|| Error::NotFound(rel.to_string()))?;
        if let Some(exp) = expected
            && exp != current
        {
            return Err(Error::Conflict {
                path: rel.into(),
                expected: exp.into(),
                current: Some(current),
                proposal: None,
            });
        }
        if attach::known_binary(rel, &bytes) {
            return Err(Error::NotText(rel.to_string()));
        }
        let text = String::from_utf8(bytes).map_err(|_| Error::NotText(rel.to_string()))?;
        let (new, extra) = f(&text).map_err(|reason| Error::Edit {
            path: rel.into(),
            reason,
        })?;
        if new == text {
            let w = Written {
                path: rel.into(),
                revision: current.clone(),
                previous: Some(current),
                changed: false,
                preserved: None,
                fallback: false,
                index_warning: None,
            };
            return Ok((w, extra));
        }
        let w = self.replace_verified(rel, &full, &current, new.as_bytes())?;
        Ok((w, extra))
    }

    /// Replace a whole file. The caller must say which revision it replaces.
    pub fn write(&mut self, rel: &str, content: &str, expected: &str) -> Result<Written> {
        let full = self.resolve(rel, true)?;
        let _lock = self.lock()?;
        self.replace_verified(rel, &full, expected, content.as_bytes())
    }

    /// Create a note that must not exist yet.
    pub fn create(&mut self, rel: &str, content: &str) -> Result<Written> {
        let full = self.resolve(rel, true)?;
        let _lock = self.lock()?;
        let revision = vaultdb_core::revision(content.as_bytes());
        let ids = self.expect(&[Intent::Write {
            path: rel.into(),
            revision: revision.clone(),
        }]);
        if let Err(e) = vaultdb_write::create(&full, content.as_bytes()) {
            self.forget(&ids);
            return Err(match e.kind() {
                io::ErrorKind::AlreadyExists => Error::AlreadyExists(rel.to_string()),
                _ => Error::Io {
                    path: rel.into(),
                    source: e,
                },
            });
        }
        Ok(self.written(rel, revision, None, None, false))
    }

    fn replace_verified(
        &mut self,
        rel: &str,
        full: &Path,
        expected: &str,
        new: &[u8],
    ) -> Result<Written> {
        let revision = vaultdb_core::revision(new);
        let ids = self.expect(&[Intent::Write {
            path: rel.into(),
            revision: revision.clone(),
        }]);
        let out = vaultdb_write::replace(full, expected, new).map_err(io_err(rel));
        if !matches!(out, Ok(Outcome::Committed { .. })) {
            self.forget(&ids);
        }
        match out? {
            Outcome::Committed {
                preserved,
                fallback,
            } => {
                let preserved = preserved.map(|p| self.rel_of(&p));
                Ok(self.written(
                    rel,
                    revision,
                    Some(expected.to_string()),
                    preserved,
                    fallback,
                ))
            }
            Outcome::Conflict { current, proposal } => {
                let proposal = proposal.map(|p| self.rel_of(&p));
                // A conflict copy is a new file: let the index see it.
                if let Some(p) = &proposal {
                    let _ = self.index.sync_paths(&[p]);
                }
                Err(Error::Conflict {
                    path: rel.into(),
                    expected: expected.into(),
                    current,
                    proposal,
                })
            }
        }
    }

    /// Refresh the index, then describe the write (read-your-writes).
    fn written(
        &mut self,
        rel: &str,
        revision: String,
        previous: Option<String>,
        preserved: Option<String>,
        fallback: bool,
    ) -> Written {
        let mut paths = vec![rel];
        paths.extend(preserved.as_deref());
        let index_warning = self.index.sync_paths(&paths).err().map(|e| e.to_string());
        Written {
            path: rel.into(),
            revision,
            previous,
            changed: true,
            preserved,
            fallback,
            index_warning,
        }
    }
}
