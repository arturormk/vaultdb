//! Multi-file transactions with crash recovery (spike 4, §20, §33.6).
//!
//! A transaction is a list of [`Op`]s that is applied completely or not at
//! all, as far as VaultDB's own clients can tell. Layout:
//!
//! ```text
//! .vaultdb/transactions/<id>.journal   JSON lines: plan, "prepared", "committed"
//! <dir>/.vaultdb-<id>-<i>.tmp          temp beside each written file (same
//!                                      directory, so same filesystem): the new
//!                                      content before the swap, the old after
//! ```
//!
//! Commit (the caller holds the [`VaultLock`]): check every expected revision
//! → journal the plan → create missing folders, write and fsync the temps →
//! "prepared" → apply each op (writes by `RENAME_EXCHANGE` with the displaced
//! content checked; creates and moves by `RENAME_NOREPLACE`, the moved content
//! checked; deletes by renaming the file to its temp) → fsync the folders →
//! "committed" → remove the temps (the old contents) and the journal.
//!
//! Any mismatch on the way rolls everything back and reports a conflict.
//! Recovery does not trust per-step records: it compares what is actually at
//! each path with the planned revisions, so a crash between any two system
//! calls is handled like one at a step boundary. Without "committed" it rolls
//! back; with it, it only cleans up. What it cannot decide safely (a file
//! changed again by someone else in the middle) it leaves in place, keeps the
//! old content as a conflict copy, and reports.
//!
//! External programs can see a half-applied transaction for the duration of
//! the swaps (microseconds to milliseconds); VaultDB clients cannot, because
//! writes are serialized by the lock.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value as Json, json};
use vaultdb_core::revision;

use crate::VaultLock;
use crate::copies::Holds;
use crate::fsx;

/// The new content of a file a transaction writes or creates.
#[derive(Debug, Clone, PartialEq)]
pub enum Content {
    /// The bytes, in memory.
    Bytes(Vec<u8>),
    /// A file the caller wrote on the vault's filesystem (an upload staged
    /// in VaultDB's operational folder) and sealed with [`fsx::seal`]
    /// (fsynced and hashed, before taking the lock): large content that
    /// never passes through memory and is not read again under the lock.
    /// The transaction moves it into place (copying it only across
    /// filesystems) after checking it is unchanged; it is gone afterwards,
    /// whether the transaction commits or not.
    Staged(fsx::Sealed),
}

impl Content {
    pub fn revision(&self) -> String {
        match self {
            Content::Bytes(b) => revision(b),
            Content::Staged(s) => s.revision.clone(),
        }
    }

    /// Put the content at `tmp` (which must not exist), fsynced, with the
    /// permissions of `like` when given.
    fn put(&self, tmp: &Path, like: Option<&Path>) -> io::Result<()> {
        match self {
            Content::Bytes(b) => fsx::write_new(tmp, b, like),
            Content::Staged(s) => fsx::place_sealed(s, tmp, like),
        }
    }
}

impl From<Vec<u8>> for Content {
    fn from(b: Vec<u8>) -> Content {
        Content::Bytes(b)
    }
}

/// One change of a transaction. Paths are vault-relative, with `/`.
/// Ops apply in the order given; a later op sees the result of earlier ones
/// (a note can be written, then moved).
#[derive(Debug, Clone, PartialEq)]
pub enum Op {
    /// Replace a file that must be at revision `expected`.
    Write {
        path: String,
        expected: String,
        content: Content,
    },
    /// Create a file that must not exist (missing folders are created).
    Create { path: String, content: Content },
    /// Delete a file that must be at revision `expected`.
    Delete { path: String, expected: String },
    /// Rename `from` (at revision `expected`) to `to`, which must not exist.
    /// Missing folders are created; the file keeps its inode and metadata.
    Move {
        from: String,
        to: String,
        expected: String,
    },
    /// Rename the folder `from`, with everything in it, to `to`, which must
    /// not exist (missing parent folders are created). It must be the last
    /// op that touches anything in either folder: earlier ops may write
    /// files inside `from`, at their old paths.
    MoveDir { from: String, to: String },
}

#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// Every op was applied.
    Committed {
        /// Late external writes to a replaced file, kept as conflict copies
        /// (vault-relative). The transaction's content is in place.
        preserved: Vec<String>,
    },
    /// Nothing was changed, except possibly a conflict copy holding the
    /// proposed content of `path`.
    Conflict {
        path: String,
        /// What was expected at `path` (`None`: that it does not exist).
        expected: Option<String>,
        /// What is there now (`None`: nothing).
        current: Option<String>,
        /// Conflict copy of the proposed content (vault-relative).
        proposal: Option<String>,
        /// Files another program changed while the transaction was undone,
        /// left as that program wrote them; each message says where the
        /// earlier content went.
        unresolved: Vec<String>,
    },
}

/// What [`recover`] did.
#[derive(Debug, Default, PartialEq)]
pub struct Recovered {
    /// Unfinished transactions undone.
    pub rolled_back: usize,
    /// Committed transactions whose leftovers were removed.
    pub cleaned: usize,
    /// Files that could not be put back safely; each message says where the
    /// content went.
    pub unresolved: Vec<String>,
}

/// The transactions folder inside VaultDB's operational folder.
pub fn txn_dir(ops_dir: &Path) -> PathBuf {
    ops_dir.join("transactions")
}

struct Journal(File);

impl Journal {
    fn append(&mut self, v: Json) -> io::Result<()> {
        writeln!(self.0, "{v}")?;
        self.0.sync_all()
    }
}

/// One op as the journal records it: enough to undo it from the disk state.
#[derive(Debug, Clone, PartialEq)]
struct Entry {
    kind: &'static str,
    path: String,
    /// Move target.
    to: Option<String>,
    /// Vault-relative temp (writes, creates, deletes).
    tmp: Option<String>,
    expected: Option<String>,
    new: Option<String>,
}

#[derive(Debug, Default)]
struct Plan {
    /// The transaction's id (its journal's name, and part of its temps' names).
    id: String,
    entries: Vec<Entry>,
    /// Folders the transaction created, parents first.
    dirs: Vec<String>,
    committed: bool,
}

fn join(vault: &Path, rel: &str) -> PathBuf {
    vault.join(rel)
}

/// Is `p` inside the folder `dir`?
fn under(p: &str, dir: &str) -> bool {
    p.len() > dir.len() && p.starts_with(dir) && p.as_bytes()[dir.len()] == b'/'
}

fn op_paths(op: &Op) -> Vec<&str> {
    match op {
        Op::Write { path, .. } | Op::Create { path, .. } | Op::Delete { path, .. } => vec![path],
        Op::Move { from, to, .. } | Op::MoveDir { from, to } => vec![from, to],
    }
}

impl Plan {
    /// Where `rel` is once the plan's folder moves are done.
    fn relocated(&self, rel: &str) -> String {
        for e in self.entries.iter().filter(|e| e.kind == "movedir") {
            if let Some(to) = &e.to
                && under(rel, &e.path)
            {
                return format!("{to}{}", &rel[e.path.len()..]);
            }
        }
        rel.to_string()
    }
}

fn rel_parent(rel: &str) -> &str {
    rel.rsplit_once('/').map_or("", |(d, _)| d)
}

fn cur_rev(p: &Path) -> io::Result<Option<String>> {
    fsx::file_rev(p)
}

/// Missing folders above `rel`, parents first.
fn missing_dirs(vault: &Path, rel: &str, out: &mut Vec<String>) {
    let mut chain = Vec::new();
    let mut d = rel_parent(rel);
    while !d.is_empty() && !join(vault, d).is_dir() {
        chain.push(d.to_string());
        d = rel_parent(d);
    }
    for d in chain.into_iter().rev() {
        if !out.contains(&d) {
            out.push(d);
        }
    }
}

static SEQ: AtomicU64 = AtomicU64::new(0);

/// Apply `ops` as one transaction. The caller holds the vault lock.
pub fn commit(vault: &Path, ops_dir: &Path, lock: &VaultLock, ops: &[Op]) -> io::Result<Outcome> {
    commit_with(vault, ops_dir, lock, ops, &mut |_| false)
}

/// Raised by the test hook: stop as if the process died here.
const CRASH: &str = "vaultdb-txn: injected crash";

/// [`commit`] with a hook called after each durable step; when it returns
/// true the commit stops at once, as if the process died there (tests).
fn commit_with(
    vault: &Path,
    ops_dir: &Path,
    _lock: &VaultLock,
    ops: &[Op],
    hook: &mut dyn FnMut(&str) -> bool,
) -> io::Result<Outcome> {
    let crash = |hook: &mut dyn FnMut(&str) -> bool, step: &str| -> io::Result<()> {
        if hook(step) {
            Err(io::Error::other(CRASH))
        } else {
            Ok(())
        }
    };

    // 1. Check every precondition against the disk, following the ops in
    // order (a path an earlier op changes is checked against that change).
    // `None` in the map: the path is free (exists() also catches a folder or
    // an unreadable file there).
    let mut state: HashMap<String, Option<String>> = HashMap::new();
    let at = |state: &HashMap<String, Option<String>>, p: &str| -> io::Result<Option<String>> {
        match state.get(p) {
            Some(s) => Ok(s.clone()),
            None => cur_rev(&join(vault, p)),
        }
    };
    let occupied = |state: &HashMap<String, Option<String>>, p: &str| match state.get(p) {
        Some(s) => s.is_some(),
        None => join(vault, p).exists(),
    };
    let mut changes: Vec<(String, Option<String>)> = Vec::new();
    let mut moved_dirs: Vec<(String, String)> = Vec::new();
    for op in ops {
        let conflict = |path: &str, expected: Option<&str>, current: Option<String>| {
            Ok(Outcome::Conflict {
                path: path.to_string(),
                expected: expected.map(String::from),
                current,
                proposal: None,
                unresolved: vec![],
            })
        };
        if let Some(p) = op_paths(op).into_iter().find(|p| {
            moved_dirs
                .iter()
                .any(|(f, t)| !matches!(op, Op::MoveDir { .. }) && (under(p, f) || under(p, t)))
        }) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{p}: changed after its folder was moved in the same change"),
            ));
        }
        match op {
            Op::Write {
                path,
                expected,
                content,
            } => {
                let cur = at(&state, path)?;
                if cur.as_deref() != Some(expected) {
                    return conflict(path, Some(expected), cur);
                }
                if content.revision() == *expected {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{path}: a write that changes nothing"),
                    ));
                }
                changes.push((path.clone(), Some(content.revision())));
            }
            Op::Create { path, content } => {
                if occupied(&state, path) {
                    return conflict(path, None, at(&state, path).ok().flatten());
                }
                changes.push((path.clone(), Some(content.revision())));
            }
            Op::Delete { path, expected } => {
                let cur = at(&state, path)?;
                if cur.as_deref() != Some(expected) {
                    return conflict(path, Some(expected), cur);
                }
                changes.push((path.clone(), None));
            }
            Op::Move { from, to, expected } => {
                let cur = at(&state, from)?;
                if cur.as_deref() != Some(expected) {
                    return conflict(from, Some(expected), cur);
                }
                if occupied(&state, to) {
                    return conflict(to, None, at(&state, to).ok().flatten());
                }
                changes.push((from.clone(), None));
                changes.push((to.clone(), Some(expected.clone())));
            }
            Op::MoveDir { from, to } => {
                let src = join(vault, from);
                let is_dir = std::fs::symlink_metadata(&src).is_ok_and(|m| m.is_dir());
                if !is_dir || state.contains_key(from) {
                    return conflict(from, None, None);
                }
                if occupied(&state, to) {
                    return conflict(to, None, at(&state, to).ok().flatten());
                }
                moved_dirs.push((from.clone(), to.clone()));
            }
        }
        for (p, s) in changes.drain(..) {
            state.insert(p, s);
        }
    }

    // 2. Journal the plan.
    let id = format!(
        "{}-{}-{}",
        fsx::now_stamp(),
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    );
    let mut plan = Plan::default();
    for (i, op) in ops.iter().enumerate() {
        let tmp = |p: &str| {
            let d = rel_parent(p);
            let name = format!(".vaultdb-{id}-{i}.tmp");
            Some(if d.is_empty() {
                name
            } else {
                format!("{d}/{name}")
            })
        };
        let e = match op {
            Op::Write {
                path,
                expected,
                content,
            } => Entry {
                kind: "write",
                path: path.clone(),
                to: None,
                tmp: tmp(path),
                expected: Some(expected.clone()),
                new: Some(content.revision()),
            },
            Op::Create { path, content } => {
                missing_dirs(vault, path, &mut plan.dirs);
                Entry {
                    kind: "create",
                    path: path.clone(),
                    to: None,
                    tmp: tmp(path),
                    expected: None,
                    new: Some(content.revision()),
                }
            }
            Op::Delete { path, expected } => Entry {
                kind: "delete",
                path: path.clone(),
                to: None,
                tmp: tmp(path),
                expected: Some(expected.clone()),
                new: None,
            },
            Op::Move { from, to, expected } => {
                missing_dirs(vault, to, &mut plan.dirs);
                Entry {
                    kind: "move",
                    path: from.clone(),
                    to: Some(to.clone()),
                    tmp: None,
                    expected: Some(expected.clone()),
                    new: Some(expected.clone()),
                }
            }
            Op::MoveDir { from, to } => {
                missing_dirs(vault, to, &mut plan.dirs);
                Entry {
                    kind: "movedir",
                    path: from.clone(),
                    to: Some(to.clone()),
                    tmp: None,
                    expected: None,
                    new: None,
                }
            }
        };
        plan.entries.push(e);
    }
    let jdir = txn_dir(ops_dir);
    std::fs::create_dir_all(&jdir)?;
    let jpath = jdir.join(format!("{id}.journal"));
    let mut j = Journal(
        OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&jpath)?,
    );
    let entries: Vec<Json> = plan
        .entries
        .iter()
        .map(|e| {
            json!({"kind": e.kind, "path": e.path, "to": e.to, "tmp": e.tmp,
                   "expected": e.expected, "new": e.new})
        })
        .collect();
    j.append(json!({"begin": id, "ops": entries, "dirs": plan.dirs}))?;
    fsx::fsync_dir(&jdir)?;
    crash(hook, "journal")?;

    let result = apply(vault, ops, &plan, &mut j, hook);
    match result {
        Ok(out) => {
            std::fs::remove_file(&jpath)?;
            fsx::fsync_dir(&jdir)?;
            crash(hook, "done")?;
            Ok(out)
        }
        Err(e) if e.to_string() == CRASH => Err(e),
        Err(e) => {
            // Undo now rather than at the next start. If that fails too, the
            // journal stays and recovery tries again.
            let plan = read_plan(&jpath)?;
            if plan.committed {
                return Err(e);
            }
            let unresolved = rollback(vault, &plan)?;
            std::fs::remove_file(&jpath)?;
            if unresolved.is_empty() {
                Err(e)
            } else {
                Err(io::Error::new(
                    e.kind(),
                    format!("{e}; undoing it left: {}", unresolved.join("; ")),
                ))
            }
        }
    }
}

/// Steps 3 to 6 of a commit; on a conflict, rolls back and reports it.
fn apply(
    vault: &Path,
    ops: &[Op],
    plan: &Plan,
    j: &mut Journal,
    hook: &mut dyn FnMut(&str) -> bool,
) -> io::Result<Outcome> {
    let crash = |hook: &mut dyn FnMut(&str) -> bool, step: &str| -> io::Result<()> {
        if hook(step) {
            Err(io::Error::other(CRASH))
        } else {
            Ok(())
        }
    };
    let tmp_of = |e: &Entry| join(vault, e.tmp.as_deref().unwrap_or_default());

    // 3. Folders, then temps with the new content, fsynced; then "prepared".
    for d in &plan.dirs {
        match std::fs::create_dir(join(vault, d)) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
            _ => {}
        }
    }
    let mut dirs: Vec<PathBuf> = Vec::new();
    for e in &plan.entries {
        for p in [Some(&e.path), e.to.as_ref()].into_iter().flatten() {
            dirs.push(fsx::parent(&join(vault, p)).to_path_buf());
        }
    }
    for d in &plan.dirs {
        dirs.push(fsx::parent(&join(vault, d)).to_path_buf());
    }
    dirs.sort();
    dirs.dedup();
    for (i, (op, e)) in ops.iter().zip(&plan.entries).enumerate() {
        match op {
            Op::Write { path, content, .. } => content.put(&tmp_of(e), Some(&join(vault, path)))?,
            Op::Create { content, .. } => content.put(&tmp_of(e), None)?,
            Op::Delete { .. } | Op::Move { .. } | Op::MoveDir { .. } => continue,
        }
        crash(hook, &format!("temp {i}"))?;
    }
    for d in &dirs {
        fsx::fsync_dir(d)?;
    }
    j.append(json!({"prepared": true}))?;
    crash(hook, "prepared")?;

    // 4. Apply, in order.
    for (i, (op, e)) in ops.iter().zip(&plan.entries).enumerate() {
        let abs = join(vault, &e.path);
        let conflict: Option<(&str, Option<String>)> = match op {
            Op::Write { expected, .. } => match fsx::exchange(&tmp_of(e), &abs) {
                Err(x) if x.kind() == io::ErrorKind::NotFound => Some((&e.path, None)),
                Err(x) if x.kind() == io::ErrorKind::Unsupported => {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "this filesystem cannot swap files atomically \
                         (RENAME_EXCHANGE), which changes to several files need",
                    ));
                }
                Err(x) => return Err(x),
                Ok(()) => {
                    crash(hook, &format!("apply {i}"))?;
                    let displaced = cur_rev(&tmp_of(e))?;
                    (displaced.as_deref() != Some(expected)).then_some((&e.path, displaced))
                }
            },
            Op::Create { .. } => match fsx::rename_noreplace(&tmp_of(e), &abs) {
                Err(x) if x.kind() == io::ErrorKind::AlreadyExists => {
                    Some((&e.path, cur_rev(&abs)?))
                }
                Err(x) => return Err(x),
                Ok(()) => {
                    crash(hook, &format!("apply {i}"))?;
                    None
                }
            },
            Op::Delete { expected, .. } => match fsx::rename_noreplace(&abs, &tmp_of(e)) {
                Err(x) if x.kind() == io::ErrorKind::NotFound => Some((&e.path, None)),
                Err(x) => return Err(x),
                Ok(()) => {
                    crash(hook, &format!("apply {i}"))?;
                    let moved = cur_rev(&tmp_of(e))?;
                    (moved.as_deref() != Some(expected)).then_some((&e.path, moved))
                }
            },
            Op::Move { to, expected, .. } => {
                let dest = join(vault, to);
                match fsx::rename_noreplace(&abs, &dest) {
                    Err(x) if x.kind() == io::ErrorKind::NotFound => Some((&e.path, None)),
                    Err(x) if x.kind() == io::ErrorKind::AlreadyExists => {
                        Some((to.as_str(), cur_rev(&dest)?))
                    }
                    Err(x) => return Err(x),
                    Ok(()) => {
                        crash(hook, &format!("apply {i}"))?;
                        let moved = cur_rev(&dest)?;
                        if moved.as_deref() != Some(expected) {
                            // Changed just before the rename: it is the
                            // user's edit of `from`; put it back there.
                            fsx::rename_noreplace(&dest, &abs)?;
                            Some((&e.path, moved))
                        } else {
                            None
                        }
                    }
                }
            }
            Op::MoveDir { to, .. } => {
                let dest = join(vault, to);
                match fsx::rename_noreplace(&abs, &dest) {
                    Err(x) if x.kind() == io::ErrorKind::NotFound => Some((&e.path, None)),
                    Err(x) if x.kind() == io::ErrorKind::AlreadyExists => Some((to.as_str(), None)),
                    Err(x) => return Err(x),
                    Ok(()) => {
                        crash(hook, &format!("apply {i}"))?;
                        None
                    }
                }
            }
        };
        if let Some((path, current)) = conflict {
            let proposal = match op {
                // A staged file is gone by now: its sender still has it.
                Op::Write {
                    path,
                    content: Content::Bytes(bytes),
                    ..
                }
                | Op::Create {
                    path,
                    content: Content::Bytes(bytes),
                } => {
                    let c = fsx::conflict_path(&join(vault, path));
                    fsx::write_new(&c, bytes, None)?;
                    crate::copies::note(&c, Holds::Yours);
                    Some(c.strip_prefix(vault).unwrap_or(&c).to_string_lossy().into())
                }
                _ => None,
            };
            let expected = match op {
                Op::Create { .. } | Op::MoveDir { .. } => None,
                Op::Move { to, .. } if to == path => None,
                Op::Write { expected, .. }
                | Op::Delete { expected, .. }
                | Op::Move { expected, .. } => Some(expected.clone()),
            };
            let unresolved = rollback(vault, plan)?;
            j.append(json!({"rolled_back": true}))?;
            return Ok(Outcome::Conflict {
                path: path.to_string(),
                expected,
                current,
                proposal,
                unresolved,
            });
        }
    }
    // The same folders, where they are now (a moved folder's files moved too).
    let mut after: Vec<PathBuf> = Vec::new();
    for e in &plan.entries {
        for p in [Some(&e.path), e.to.as_ref()].into_iter().flatten() {
            after.push(fsx::parent(&join(vault, &plan.relocated(p))).to_path_buf());
        }
    }
    after.sort();
    after.dedup();
    for d in after.iter().filter(|d| d.is_dir()) {
        fsx::fsync_dir(d)?;
    }
    crash(hook, "synced")?;

    // 5. The commit point.
    j.append(json!({"committed": true}))?;
    crash(hook, "committed")?;

    // 6. Clean up. A program that opened a replaced file just before its swap
    // may still be writing to it: keep any such late write.
    let mut preserved = Vec::new();
    if ops.iter().any(|o| matches!(o, Op::Write { .. })) {
        std::thread::sleep(crate::verified::GRACE);
    }
    for (i, e) in plan.entries.iter().enumerate() {
        let Some(t) = &e.tmp else { continue };
        let t = join(vault, &plan.relocated(t));
        if e.kind == "write" && cur_rev(&t)? != e.expected {
            let c = fsx::keep_as_conflict(&t, &join(vault, &plan.relocated(&e.path)))?;
            crate::copies::note(&c, Holds::Other);
            preserved.push(c.strip_prefix(vault).unwrap_or(&c).to_string_lossy().into());
        } else if t.exists() {
            std::fs::remove_file(&t)?;
        }
        crash(hook, &format!("clean {i}"))?;
    }
    Ok(Outcome::Committed { preserved })
}

/// Is `rel` a plain vault-relative path that recovery may touch: only
/// normal components, outside `.vaultdb`, and through no symbolic link?
fn safe_rel(vault: &Path, rel: &str) -> bool {
    let p = Path::new(rel);
    let plain = !rel.is_empty()
        && !rel.contains('\\')
        && p.components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
        && !rel
            .split('/')
            .next()
            .is_some_and(|c| c == vaultdb_core::OPS_DIR);
    if !plain {
        return false;
    }
    let mut a = vault.to_path_buf();
    for c in p.components() {
        a.push(c);
        if std::fs::symlink_metadata(&a).is_ok_and(|m| m.file_type().is_symlink()) {
            return false;
        }
    }
    true
}

/// Check a journal's plan before acting on it: every path must be a plain
/// path in the vault, and every temp the one this transaction would have
/// named beside its file. A journal that fails is not used.
fn validate(vault: &Path, id: &str, p: &Plan) -> Result<(), String> {
    for (i, e) in p.entries.iter().enumerate() {
        for r in [Some(&e.path), e.to.as_ref()].into_iter().flatten() {
            if !safe_rel(vault, r) {
                return Err(format!("unsafe path {r:?}"));
            }
        }
        if let Some(t) = &e.tmp {
            let d = rel_parent(&e.path);
            let name = format!(".vaultdb-{id}-{i}.tmp");
            let want = if d.is_empty() {
                name
            } else {
                format!("{d}/{name}")
            };
            if *t != want {
                return Err(format!("unexpected temp {t:?}"));
            }
        }
    }
    match p.dirs.iter().find(|d| !safe_rel(vault, d)) {
        Some(d) => Err(format!("unsafe folder {d:?}")),
        None => Ok(()),
    }
}

fn read_plan(jpath: &Path) -> io::Result<Plan> {
    let mut p = Plan::default();
    for line in io::BufReader::new(File::open(jpath)?).lines() {
        let Ok(v) = serde_json::from_str::<Json>(&line?) else {
            break; // a torn last line: the step it records did not complete
        };
        if let Some(id) = v["begin"].as_str() {
            p.id = id.to_string();
        }
        if let Some(ops) = v["ops"].as_array() {
            let s = |o: &Json, k: &str| o[k].as_str().map(String::from);
            for o in ops {
                let kind = match o["kind"].as_str() {
                    Some("write") => "write",
                    Some("create") => "create",
                    Some("delete") => "delete",
                    Some("move") => "move",
                    Some("movedir") => "movedir",
                    _ => "unknown",
                };
                p.entries.push(Entry {
                    kind,
                    path: s(o, "path").unwrap_or_default(),
                    to: s(o, "to"),
                    tmp: s(o, "tmp"),
                    expected: s(o, "expected"),
                    new: s(o, "new"),
                });
            }
            p.dirs = v["dirs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|d| d.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default();
        }
        p.committed |= v["committed"] == true;
    }
    Ok(p)
}

/// Undo a plan from the state on disk, last op first. Every rule is a no-op
/// for an op that was never applied. Returns what it could not put back.
fn rollback(vault: &Path, plan: &Plan) -> io::Result<Vec<String>> {
    let mut unresolved = Vec::new();
    for e in plan.entries.iter().rev() {
        let abs = join(vault, &e.path);
        let tmp = e.tmp.as_deref().map(|t| join(vault, t));
        // A moved folder is no file: its rule looks at the folders.
        let p = if e.kind == "movedir" {
            None
        } else {
            cur_rev(&abs)?
        };
        let t = match &tmp {
            Some(t) => cur_rev(t)?,
            None => None,
        };
        let ours = |r: &Option<String>| r.is_some() && *r == e.new;
        match (e.kind, &tmp) {
            ("write", Some(tmp)) => {
                if t.is_none() {
                    // never swapped and no temp, or already undone
                } else if ours(&p) {
                    fsx::exchange(tmp, &abs)?; // swap back, then drop the proposal
                    std::fs::remove_file(tmp)?;
                } else if t == e.expected {
                    // swapped, then the file changed again: keep the old content
                    let c = fsx::keep_as_conflict(tmp, &abs)?;
                    crate::copies::note(&c, Holds::Other);
                    unresolved.push(format!(
                        "{}: changed by another program during the change; its \
                         earlier content is kept in {}",
                        e.path,
                        rel(vault, &c)
                    ));
                } else {
                    std::fs::remove_file(tmp)?; // the (possibly partial) proposal
                }
            }
            ("create", Some(tmp)) => {
                if t.is_some() {
                    std::fs::remove_file(tmp)?;
                } else if ours(&p) {
                    fsx::rename_noreplace(&abs, tmp)?;
                    std::fs::remove_file(tmp)?;
                }
            }
            ("delete", Some(tmp)) => {
                if t.is_some() {
                    if p.is_none() {
                        fsx::rename_noreplace(tmp, &abs)?;
                    } else {
                        let c = fsx::keep_as_conflict(tmp, &abs)?;
                        crate::copies::note(&c, Holds::Other);
                        unresolved.push(format!(
                            "{}: created again during the change; the deleted \
                             content is kept in {}",
                            e.path,
                            rel(vault, &c)
                        ));
                    }
                }
            }
            ("move", None) => {
                let Some(to) = &e.to else { continue };
                let dest = join(vault, to);
                let d = cur_rev(&dest)?;
                if abs.exists() || d.is_none() {
                    // never moved, or already moved back
                } else if d == e.expected {
                    fsx::rename_noreplace(&dest, &abs)?;
                    fsx::fsync_dir(fsx::parent(&dest))?;
                } else {
                    unresolved.push(format!(
                        "{}: moved to {to} and then changed by another program; \
                         left at {to}",
                        e.path
                    ));
                }
            }
            ("movedir", None) => {
                let Some(to) = &e.to else { continue };
                let dest = join(vault, to);
                let moved = std::fs::symlink_metadata(&dest).is_ok_and(|m| m.is_dir());
                if !abs.exists() && moved {
                    fsx::rename_noreplace(&dest, &abs)?;
                    fsx::fsync_dir(fsx::parent(&dest))?;
                }
            }
            _ => unresolved.push(format!("{}: unknown change {:?}", e.path, e.kind)),
        }
        // A file created in folders the crash came before has no folder.
        let parent = fsx::parent(&abs);
        if parent.is_dir() {
            fsx::fsync_dir(parent)?;
        }
    }
    // Folders the transaction made, deepest first, if they are empty again.
    for d in plan.dirs.iter().rev() {
        let _ = std::fs::remove_dir(join(vault, d));
    }
    Ok(unresolved)
}

fn rel(vault: &Path, p: &Path) -> String {
    p.strip_prefix(vault).unwrap_or(p).to_string_lossy().into()
}

/// Finish or undo every transaction left by a VaultDB process that stopped
/// in the middle. Run it before reading or writing (the caller holds the lock).
pub fn recover(vault: &Path, ops_dir: &Path, _lock: &VaultLock) -> io::Result<Recovered> {
    let mut out = Recovered::default();
    let dir = txn_dir(ops_dir);
    let rd = match std::fs::read_dir(&dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    let mut journals: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "journal"))
        .collect();
    if journals.is_empty() {
        return Ok(out);
    }
    journals.sort();
    // Undo the newest first: a later transaction may build on an earlier one.
    for jp in journals.iter().rev() {
        let plan = read_plan(jp)?;
        let named = jp
            .file_stem()
            .is_some_and(|s| s.to_string_lossy() == plan.id);
        let checked = if named {
            validate(vault, &plan.id, &plan)
        } else {
            Err("its name does not match its id".into())
        };
        if let Err(why) = checked {
            // Not ours to act on: set it aside, once, and say so.
            let aside = jp.with_extension("rejected");
            std::fs::rename(jp, &aside)?;
            out.unresolved.push(format!(
                "{}: not used ({why}); kept as {}",
                jp.display(),
                aside.display()
            ));
            continue;
        }
        if plan.committed {
            for e in &plan.entries {
                let Some(t) = &e.tmp else { continue };
                let t = join(vault, &plan.relocated(t));
                if e.kind == "write" && t.exists() && cur_rev(&t)? != e.expected {
                    let c = fsx::keep_as_conflict(&t, &join(vault, &plan.relocated(&e.path)))?;
                    crate::copies::note(&c, Holds::Other);
                    out.unresolved.push(format!(
                        "{}: written to by another program while it was replaced; \
                         that write is kept in {}",
                        e.path,
                        rel(vault, &c)
                    ));
                } else if t.exists() {
                    std::fs::remove_file(t)?;
                }
            }
            out.cleaned += 1;
        } else {
            out.unresolved.extend(rollback(vault, &plan)?);
            out.rolled_back += 1;
        }
        std::fs::remove_file(jp)?;
    }
    fsx::fsync_dir(&dir)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn vault(name: &str) -> (PathBuf, PathBuf) {
        let d = std::env::temp_dir().join(format!("vaultdb-txn-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let ops = d.join(".vaultdb");
        (d, ops)
    }

    fn lock(ops: &Path) -> VaultLock {
        VaultLock::acquire(ops, Duration::ZERO).unwrap()
    }

    const OLD: &[(&str, &str)] = &[
        ("a.md", "---\nqty: 1\n---\nA\n"),
        ("b.md", "B old\n"),
        ("sub/c.md", "C old\n"),
        ("d.md", "D\n"),
        ("m.md", "M [[a]]\n"),
    ];

    /// Five kinds of change, including a note written and then moved into a
    /// folder that does not exist yet.
    fn fixture(v: &Path) -> Vec<Op> {
        for (p, c) in OLD {
            std::fs::create_dir_all(fsx::parent(&v.join(p))).unwrap();
            std::fs::write(v.join(p), c).unwrap();
        }
        let r = |s: &str| revision(s.as_bytes());
        vec![
            Op::Write {
                path: "a.md".into(),
                expected: r(OLD[0].1),
                content: b"---\nqty: 2\n---\nA\n".to_vec().into(),
            },
            Op::Write {
                path: "sub/c.md".into(),
                expected: r(OLD[2].1),
                content: b"C new\n".to_vec().into(),
            },
            Op::Create {
                path: "sub/new.md".into(),
                content: b"created\n".to_vec().into(),
            },
            Op::Delete {
                path: "d.md".into(),
                expected: r(OLD[3].1),
            },
            Op::Write {
                path: "m.md".into(),
                expected: r(OLD[4].1),
                content: b"M [[a]] moved\n".to_vec().into(),
            },
            Op::Move {
                from: "m.md".into(),
                to: "x/y/m.md".into(),
                expected: r("M [[a]] moved\n"),
            },
        ]
    }

    /// Every file of the vault outside `.vaultdb`, with its content.
    fn files(v: &Path) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut stack = vec![v.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    if e.file_name() != ".vaultdb" {
                        stack.push(p);
                    }
                } else {
                    out.push((rel(v, &p), std::fs::read_to_string(&p).unwrap()));
                }
            }
        }
        out.sort();
        out
    }

    fn dirs(v: &Path) -> Vec<String> {
        let mut out = Vec::new();
        let mut stack = vec![v.to_path_buf()];
        while let Some(d) = stack.pop() {
            for e in std::fs::read_dir(&d).unwrap().flatten() {
                if e.path().is_dir() && e.file_name() != ".vaultdb" {
                    out.push(rel(v, &e.path()));
                    stack.push(e.path());
                }
            }
        }
        out.sort();
        out
    }

    fn old_state() -> Vec<(String, String)> {
        let mut v: Vec<_> = OLD
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect();
        v.sort();
        v
    }

    fn new_state() -> Vec<(String, String)> {
        let mut v: Vec<(String, String)> = [
            ("a.md", "---\nqty: 2\n---\nA\n"),
            ("b.md", "B old\n"),
            ("sub/c.md", "C new\n"),
            ("sub/new.md", "created\n"),
            ("x/y/m.md", "M [[a]] moved\n"),
        ]
        .iter()
        .map(|(p, c)| (p.to_string(), c.to_string()))
        .collect();
        v.sort();
        v
    }

    fn journals(ops: &Path) -> usize {
        std::fs::read_dir(txn_dir(ops)).map_or(0, |d| d.count())
    }

    #[test]
    fn commits_everything() {
        let (v, ops) = vault("commit");
        let plan = fixture(&v);
        let l = lock(&ops);
        let out = commit(&v, &ops, &l, &plan).unwrap();
        assert_eq!(out, Outcome::Committed { preserved: vec![] });
        assert_eq!(files(&v), new_state());
        assert_eq!(journals(&ops), 0);
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn a_crash_at_any_step_recovers_to_all_old_or_all_new() {
        // Count the steps of an undisturbed run, then crash after each one.
        let (v, ops) = vault("steps");
        let plan = fixture(&v);
        let mut steps = Vec::new();
        commit_with(&v, &ops, &lock(&ops), &plan, &mut |s| {
            steps.push(s.to_string());
            false
        })
        .unwrap();
        assert!(steps.len() > 10, "{steps:?}");
        let committed = steps.iter().position(|s| s == "committed").unwrap();
        for (n, step) in steps.iter().enumerate() {
            let (v, ops) = vault(&format!("crash-{n}"));
            let plan = fixture(&v);
            let mut k = 0;
            let r = commit_with(&v, &ops, &lock(&ops), &plan, &mut |_| {
                k += 1;
                k == n + 1
            });
            if step == "done" {
                // After the journal is gone there is nothing left to recover.
                assert!(r.is_err());
                assert_eq!(files(&v), new_state());
                continue;
            }
            assert_eq!(r.unwrap_err().to_string(), CRASH, "step {step}");
            let rec = recover(&v, &ops, &lock(&ops)).unwrap();
            assert!(rec.unresolved.is_empty(), "{step}: {rec:?}");
            if n < committed {
                assert_eq!(rec.rolled_back, 1, "{step}");
                assert_eq!(files(&v), old_state(), "crash after {step}");
                assert_eq!(dirs(&v), vec!["sub"], "crash after {step}");
            } else {
                assert_eq!(rec.cleaned, 1, "{step}");
                assert_eq!(files(&v), new_state(), "crash after {step}");
            }
            assert_eq!(journals(&ops), 0);
            std::fs::remove_dir_all(&v).unwrap();
        }
        std::fs::remove_dir_all(&v).unwrap();
    }

    /// The shapes attachments use: a file created in new folders with a
    /// note written (attach and embed), and a file written with its old
    /// version created in `.trash/` (replace).
    #[test]
    fn attach_and_replace_shaped_changes_recover_from_a_crash_anywhere() {
        let old: &[(&str, &str)] = &[("n.md", "note\n"), ("img/x.png", "x old")];
        let r = |s: &str| revision(s.as_bytes());
        let plans = || {
            vec![
                vec![
                    Op::Create {
                        path: "Att/2026/new.png".into(),
                        content: b"png bytes".to_vec().into(),
                    },
                    Op::Write {
                        path: "n.md".into(),
                        expected: r("note\n"),
                        content: b"note\n![[new.png]]\n".to_vec().into(),
                    },
                ],
                vec![
                    Op::Create {
                        path: ".trash/img/x.png".into(),
                        content: b"x old".to_vec().into(),
                    },
                    Op::Write {
                        path: "img/x.png".into(),
                        expected: r("x old"),
                        content: b"x new".to_vec().into(),
                    },
                ],
            ]
        };
        for (k, plan) in plans().into_iter().enumerate() {
            let (v, ops) = vault(&format!("att{k}-steps"));
            put(&v, old);
            let before = files(&v);
            let mut steps = Vec::new();
            commit_with(&v, &ops, &lock(&ops), &plan, &mut |s| {
                steps.push(s.to_string());
                false
            })
            .unwrap();
            let after = files(&v);
            let committed = steps.iter().position(|s| s == "committed").unwrap();
            std::fs::remove_dir_all(&v).unwrap();
            for (n, step) in steps.iter().enumerate() {
                if step == "done" {
                    continue;
                }
                let (v, ops) = vault(&format!("att{k}-crash-{n}"));
                put(&v, old);
                let mut i = 0;
                let e = commit_with(&v, &ops, &lock(&ops), &plan, &mut |_| {
                    i += 1;
                    i == n + 1
                });
                assert_eq!(e.unwrap_err().to_string(), CRASH);
                let rec = recover(&v, &ops, &lock(&ops))
                    .unwrap_or_else(|e| panic!("plan {k}, crash after {step}: {e}"));
                assert!(rec.unresolved.is_empty(), "{step}: {rec:?}");
                let want = if n < committed { &before } else { &after };
                assert_eq!(&files(&v), want, "plan {k}, crash after {step}");
                assert_eq!(journals(&ops), 0);
                std::fs::remove_dir_all(&v).unwrap();
            }
        }
    }

    /// Uploads staged on disk: the replace shape of `replace_staged` (the
    /// old version copied to the trash, the new one written), crashed after
    /// every step. The staged files are never left in the vault.
    #[test]
    fn staged_content_recovers_from_a_crash_anywhere() {
        let old: &[(&str, &str)] = &[("img/x.bin", "x old")];
        let r = |s: &str| revision(s.as_bytes());
        let plan = |ops: &Path| {
            let up = ops.join("uploads");
            std::fs::create_dir_all(&up).unwrap();
            std::fs::write(up.join("a.old"), "x old").unwrap();
            std::fs::write(up.join("a.part"), "x new").unwrap();
            let sealed = |f: &str| fsx::seal(&up.join(f)).unwrap();
            assert_eq!(sealed("a.old").revision, r("x old"));
            vec![
                Op::Create {
                    path: ".trash/img/x.bin".into(),
                    content: Content::Staged(sealed("a.old")),
                },
                Op::Write {
                    path: "img/x.bin".into(),
                    expected: r("x old"),
                    content: Content::Staged(sealed("a.part")),
                },
            ]
        };
        let (v, ops) = vault("staged-steps");
        put(&v, old);
        let before = files(&v);
        let mut steps = Vec::new();
        let p = plan(&ops);
        commit_with(&v, &ops, &lock(&ops), &p, &mut |s| {
            steps.push(s.to_string());
            false
        })
        .unwrap();
        let after = files(&v);
        assert_eq!(
            after,
            vec![
                (".trash/img/x.bin".into(), "x old".into()),
                ("img/x.bin".into(), "x new".into())
            ]
        );
        assert!(!ops.join("uploads/a.part").exists());
        let committed = steps.iter().position(|s| s == "committed").unwrap();
        std::fs::remove_dir_all(&v).unwrap();
        for (n, step) in steps.iter().enumerate() {
            if step == "done" {
                continue;
            }
            let (v, ops) = vault(&format!("staged-crash-{n}"));
            put(&v, old);
            let p = plan(&ops);
            let mut i = 0;
            let e = commit_with(&v, &ops, &lock(&ops), &p, &mut |_| {
                i += 1;
                i == n + 1
            });
            assert_eq!(e.unwrap_err().to_string(), CRASH);
            let rec = recover(&v, &ops, &lock(&ops))
                .unwrap_or_else(|e| panic!("crash after {step}: {e}"));
            assert!(rec.unresolved.is_empty(), "{step}: {rec:?}");
            let want = if n < committed { &before } else { &after };
            assert_eq!(&files(&v), want, "crash after {step}");
            assert_eq!(journals(&ops), 0);
            std::fs::remove_dir_all(&v).unwrap();
        }
    }

    /// Staged content written to after it was sealed is refused, and
    /// nothing changes: the length or the modification time differs.
    #[test]
    fn staged_content_is_checked() {
        for (n, change) in ["x newer, and longer", "x neW"].into_iter().enumerate() {
            let (v, ops) = vault(&format!("staged-check-{n}"));
            put(&v, &[("x.bin", "x old")]);
            std::fs::create_dir_all(ops.join("uploads")).unwrap();
            let staged = ops.join("uploads/b.part");
            std::fs::write(&staged, "x new").unwrap();
            let sealed = fsx::seal(&staged).unwrap();
            assert_eq!(sealed.revision, revision(b"x new"));
            assert_eq!(sealed.size(), 5);
            // Same length: only the modification time tells; make sure it moves.
            let f = std::fs::OpenOptions::new()
                .write(true)
                .open(&staged)
                .unwrap();
            std::io::Write::write_all(&mut &f, change.as_bytes()).unwrap();
            f.set_modified(std::time::SystemTime::now() + Duration::from_secs(1))
                .unwrap();
            drop(f);
            let e = commit(
                &v,
                &ops,
                &lock(&ops),
                &[Op::Write {
                    path: "x.bin".into(),
                    expected: revision(b"x old"),
                    content: Content::Staged(sealed),
                }],
            )
            .unwrap_err();
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{e}");
            assert_eq!(files(&v), vec![("x.bin".into(), "x old".into())]);
            assert_eq!(journals(&ops), 0);
            std::fs::remove_dir_all(&v).unwrap();
        }
    }

    fn put(v: &Path, files: &[(&str, &str)]) {
        for (p, c) in files {
            std::fs::create_dir_all(fsx::parent(&v.join(p))).unwrap();
            std::fs::write(v.join(p), c).unwrap();
        }
    }

    fn sorted(files: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut v: Vec<_> = files
            .iter()
            .map(|(p, c)| (p.to_string(), c.to_string()))
            .collect();
        v.sort();
        v
    }

    #[test]
    fn a_folder_move_with_link_rewrites_recovers_from_a_crash_anywhere() {
        let old: &[(&str, &str)] = &[
            ("Web/a.md", "[b](b.md) [h](../Home.md)\n"),
            ("Web/b.md", "B\n"),
            ("Web/.hidden/x.bin", "x\n"),
            ("Home.md", "[[Web/a]]\n"),
        ];
        let new: &[(&str, &str)] = &[
            ("Archive/2026/Web/a.md", "[b](b.md) [h](../../Home.md)\n"),
            ("Archive/2026/Web/b.md", "B\n"),
            ("Archive/2026/Web/.hidden/x.bin", "x\n"),
            ("Home.md", "[[Archive/2026/Web/a]]\n"),
        ];
        let r = |s: &str| revision(s.as_bytes());
        let plan = vec![
            Op::Write {
                path: "Home.md".into(),
                expected: r(old[3].1),
                content: new[3].1.as_bytes().to_vec().into(),
            },
            Op::Write {
                path: "Web/a.md".into(),
                expected: r(old[0].1),
                content: new[0].1.as_bytes().to_vec().into(),
            },
            Op::MoveDir {
                from: "Web".into(),
                to: "Archive/2026/Web".into(),
            },
        ];
        let mut steps = Vec::new();
        let (v, ops) = vault("dir-steps");
        put(&v, old);
        commit_with(&v, &ops, &lock(&ops), &plan, &mut |s| {
            steps.push(s.to_string());
            false
        })
        .unwrap();
        assert_eq!(files(&v), sorted(new));
        std::fs::remove_dir_all(&v).unwrap();
        let committed = steps.iter().position(|s| s == "committed").unwrap();
        for (n, step) in steps.iter().enumerate() {
            let (v, ops) = vault(&format!("dir-crash-{n}"));
            put(&v, old);
            let mut k = 0;
            let res = commit_with(&v, &ops, &lock(&ops), &plan, &mut |_| {
                k += 1;
                k == n + 1
            });
            assert!(res.is_err(), "{step}");
            let rec = recover(&v, &ops, &lock(&ops)).unwrap();
            assert!(rec.unresolved.is_empty(), "{step}: {rec:?}");
            if n < committed {
                assert_eq!(files(&v), sorted(old), "crash after {step}");
                assert_eq!(dirs(&v), ["Web", "Web/.hidden"], "crash after {step}");
            } else {
                assert_eq!(files(&v), sorted(new), "crash after {step}");
            }
            assert_eq!(journals(&ops), 0);
            std::fs::remove_dir_all(&v).unwrap();
        }
    }

    #[test]
    fn a_folder_move_onto_something_or_after_its_contents_changed_is_refused() {
        let (v, ops) = vault("dir-refused");
        put(&v, &[("Web/a.md", "A\n"), ("Old/x.md", "X\n")]);
        let l = lock(&ops);
        let out = commit(
            &v,
            &ops,
            &l,
            &[Op::MoveDir {
                from: "Web".into(),
                to: "Old".into(),
            }],
        )
        .unwrap();
        assert!(
            matches!(&out, Outcome::Conflict { path, .. } if path == "Old"),
            "{out:?}"
        );
        let e = commit(
            &v,
            &ops,
            &l,
            &[
                Op::MoveDir {
                    from: "Web".into(),
                    to: "New".into(),
                },
                Op::Delete {
                    path: "New/a.md".into(),
                    expected: revision(b"A\n"),
                },
            ],
        )
        .unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::InvalidInput);
        assert_eq!(files(&v).len(), 2);
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn a_journal_with_foreign_paths_is_set_aside_not_used() {
        let (v, ops) = vault("forged");
        let outside = v.with_extension("outside");
        std::fs::write(&outside, "keep me\n").unwrap();
        std::fs::write(v.join("a.md"), "A\n").unwrap();
        let dir = txn_dir(&ops);
        std::fs::create_dir_all(&dir).unwrap();
        let forged = [
            json!({"kind": "create", "path": "../x.md", "tmp": "../x.outside", "new": "n"}),
            json!({"kind": "create", "path": "a.md", "tmp": "a.md", "new": "n"}),
            json!({"kind": "move", "path": ".vaultdb/locks/write.lock", "to": "a.md", "expected": "e"}),
        ];
        for (n, op) in forged.iter().enumerate() {
            let id = format!("forged-{n}");
            let line = json!({"begin": id, "ops": [op], "dirs": []});
            std::fs::write(dir.join(format!("{id}.journal")), format!("{line}\n")).unwrap();
        }
        let rec = recover(&v, &ops, &lock(&ops)).unwrap();
        assert_eq!(rec.unresolved.len(), 3, "{rec:?}");
        assert_eq!(rec.rolled_back + rec.cleaned, 0);
        assert_eq!(std::fs::read_to_string(&outside).unwrap(), "keep me\n");
        assert_eq!(std::fs::read_to_string(v.join("a.md")).unwrap(), "A\n");
        // Set aside once: the next recovery has nothing to do.
        let rec = recover(&v, &ops, &lock(&ops)).unwrap();
        assert_eq!(rec, Recovered::default());
        std::fs::remove_file(&outside).unwrap();
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn a_stale_revision_changes_nothing() {
        let (v, ops) = vault("stale");
        let plan = fixture(&v);
        std::fs::write(v.join("sub/c.md"), "C theirs\n").unwrap();
        let out = commit(&v, &ops, &lock(&ops), &plan).unwrap();
        let Outcome::Conflict {
            path,
            current,
            proposal,
            ..
        } = out
        else {
            panic!("{out:?}")
        };
        assert_eq!(path, "sub/c.md");
        assert_eq!(current, Some(revision(b"C theirs\n")));
        assert_eq!(proposal, None);
        let mut old = old_state();
        old.iter_mut().find(|f| f.0 == "sub/c.md").unwrap().1 = "C theirs\n".into();
        assert_eq!(files(&v), old);
        assert_eq!(journals(&ops), 0);
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn a_move_onto_an_existing_file_is_a_conflict() {
        let (v, ops) = vault("occupied");
        let plan = fixture(&v);
        std::fs::create_dir_all(v.join("x/y")).unwrap();
        std::fs::write(v.join("x/y/m.md"), "someone else\n").unwrap();
        let out = commit(&v, &ops, &lock(&ops), &plan).unwrap();
        assert!(
            matches!(&out, Outcome::Conflict { path, expected: None, .. } if path == "x/y/m.md"),
            "{out:?}"
        );
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn an_external_save_during_the_swaps_rolls_everything_back() {
        // b.md is not in the fixture's plan: add a write to it, and change it
        // on disk after the temps are prepared (between check and swap).
        let (v, ops) = vault("race");
        let mut plan = fixture(&v);
        plan.push(Op::Write {
            path: "b.md".into(),
            expected: revision(b"B old\n"),
            content: b"B new\n".to_vec().into(),
        });
        let vv = v.clone();
        let out = commit_with(&v, &ops, &lock(&ops), &plan, &mut |s| {
            if s == "prepared" {
                std::fs::write(vv.join("b.md"), "B theirs\n").unwrap();
            }
            false
        })
        .unwrap();
        let Outcome::Conflict {
            path,
            current,
            proposal: Some(copy),
            ..
        } = out
        else {
            panic!("{out:?}")
        };
        assert_eq!(path, "b.md");
        assert_eq!(current, Some(revision(b"B theirs\n")));
        assert_eq!(std::fs::read_to_string(v.join(&copy)).unwrap(), "B new\n");
        std::fs::remove_file(v.join(&copy)).unwrap();
        let mut old = old_state();
        old.iter_mut().find(|f| f.0 == "b.md").unwrap().1 = "B theirs\n".into();
        assert_eq!(files(&v), old);
        assert_eq!(dirs(&v), vec!["sub"]);
        assert_eq!(journals(&ops), 0);
        std::fs::remove_dir_all(&v).unwrap();
    }

    #[test]
    fn a_note_edited_just_before_its_move_stays_where_it_was() {
        let (v, ops) = vault("move-race");
        let plan = fixture(&v);
        let vv = v.clone();
        // m.md is written by op 4 and moved by op 5: edit it between the two.
        crate::copies::take();
        let out = commit_with(&v, &ops, &lock(&ops), &plan, &mut |s| {
            if s == "apply 4" {
                std::fs::write(vv.join("m.md"), "M theirs\n").unwrap();
            }
            false
        })
        .unwrap();
        let Outcome::Conflict {
            path, unresolved, ..
        } = &out
        else {
            panic!("{out:?}")
        };
        assert_eq!(path, "m.md");
        // The write of m.md was swapped in, then overwritten by "theirs":
        // rollback keeps theirs in place and the pre-transaction content as a
        // conflict copy, and says so.
        assert_eq!(unresolved.len(), 1, "{unresolved:?}");
        let all = files(&v);
        assert!(
            all.contains(&("m.md".into(), "M theirs\n".into())),
            "{all:?}"
        );
        assert!(
            all.iter()
                .any(|(p, c)| p.starts_with("m.conflict.") && c == OLD[4].1),
            "{all:?}"
        );
        // ...and notes the copy for the call to report.
        let noted = crate::copies::take();
        assert_eq!(noted.len(), 1, "{noted:?}");
        assert!(noted[0].0.to_string_lossy().contains("m.conflict."));
        assert_eq!(noted[0].1, Holds::Other);
        assert_eq!(files(&v).len(), OLD.len() + 1);
        assert!(!v.join("x").exists());
        std::fs::remove_dir_all(&v).unwrap();
    }
}
