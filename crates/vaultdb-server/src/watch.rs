//! Keeping the index current while the vault changes underneath (§22, MVP
//! items 12–13).
//!
//! Events only say *that* something changed; the incremental sync finds out
//! *what* (it skips unchanged files by size and mtime, so a sync of a quiet vault
//! costs a directory walk). So the watcher does not track individual files:
//!
//! - it watches exactly the directories that are part of the vault, one
//!   non-recursive watch each: excluded folders (`.git`, `.venv`, `.vaultdb`)
//!   cost no watches and send no events, so the index's own writes cannot
//!   trigger syncs;
//! - relevant events start a sync after a short quiet period (bursts from a
//!   `git checkout` or a sync client become one sync);
//! - after each sync the watched set is reconciled with the vault's
//!   directories; if a directory was added, another sync catches files created
//!   in it before its watch existed;
//! - a periodic sync covers whatever events cannot (queue overflow, watch
//!   limits, network filesystems).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use notify::event::{AccessKind, AccessMode};
use notify::{Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use vaultdb_core::ScanOptions;

use crate::core::Handle;
use crate::log::Log;

#[derive(Debug, Clone)]
pub struct WatchOptions {
    /// Quiet time after the last event before syncing.
    pub quiet: Duration,
    /// Sync at the latest this long after the first event of a burst.
    pub max_delay: Duration,
    /// Sync this often even without events.
    pub periodic: Duration,
}

impl Default for WatchOptions {
    fn default() -> Self {
        WatchOptions {
            quiet: Duration::from_millis(100),
            max_delay: Duration::from_secs(1),
            periodic: Duration::from_secs(60),
        }
    }
}

/// What a burst of events asks to sync.
#[derive(Debug, Default)]
enum Pending {
    #[default]
    Nothing,
    /// Just these files (vault-relative): they changed, appeared or went.
    Files(BTreeSet<String>),
    /// The whole vault: a folder changed, events were lost, or too many.
    Vault,
}

/// More files than this in one burst (a `git checkout`, a sync client)
/// sync the whole vault.
const MAX_FILES: usize = 1000;

impl Pending {
    fn vault(&mut self) {
        *self = Pending::Vault;
    }

    fn file(&mut self, rel: String) {
        match self {
            Pending::Vault => {}
            Pending::Nothing => *self = Pending::Files(BTreeSet::from([rel])),
            Pending::Files(s) => {
                s.insert(rel);
                if s.len() > MAX_FILES {
                    *self = Pending::Vault;
                }
            }
        }
    }

    /// Add what `ev` says changed. Files that are part of the vault are
    /// named; anything about a folder (watched, or one that is a folder now)
    /// needs the whole vault, which also watches new folders.
    fn add(&mut self, ev: &Event, root: &Path, scan: &ScanOptions, dirs: &BTreeSet<String>) {
        if ev.need_rescan() || ev.paths.is_empty() {
            return self.vault();
        }
        match ev.kind {
            // Reads and opens change nothing; a close after writing does.
            EventKind::Access(AccessKind::Close(AccessMode::Write)) => {}
            EventKind::Access(_) => return,
            _ => {}
        }
        for p in &ev.paths {
            let Ok(rel) = p.strip_prefix(root) else {
                continue;
            };
            let rel = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/");
            let name = rel.rsplit('/').next().unwrap_or(&rel);
            // VaultDB's own temp files come and go with every write.
            if vaultdb_core::is_temp(name) || !scan.includes_path(&rel) {
                continue;
            }
            if rel.is_empty()
                || dirs.contains(&rel)
                || std::fs::symlink_metadata(p).is_ok_and(|m| m.is_dir())
            {
                // A folder: possibly one being skipped (hidden or
                // excluded), which the sync leaves out anyway.
                if rel.is_empty() || scan.includes_dir(name) {
                    return self.vault();
                }
                continue;
            }
            self.file(rel);
        }
    }
}

struct Watched {
    watcher: RecommendedWatcher,
    root: PathBuf,
    dirs: BTreeSet<String>,
}

impl Watched {
    /// Watch exactly `dirs`. Returns how many watches were added.
    fn reconcile(&mut self, dirs: &[String], log: &Log) -> usize {
        let want: BTreeSet<String> = dirs.iter().cloned().collect();
        for gone in self.dirs.difference(&want).cloned().collect::<Vec<_>>() {
            let _ = self.watcher.unwatch(&self.root.join(&gone));
            self.dirs.remove(&gone);
        }
        let mut added = 0;
        for new in want.difference(&self.dirs.clone()) {
            match self
                .watcher
                .watch(&self.root.join(new), RecursiveMode::NonRecursive)
            {
                Ok(()) => {
                    self.dirs.insert(new.clone());
                    added += 1;
                }
                // Removed again since the scan: the next sync sees that.
                Err(e) if matches!(e.kind, notify::ErrorKind::PathNotFound) => {}
                Err(e) => log.line(&format!(
                    "[watch] cannot watch {new:?}: {e} (periodic sync still covers it)"
                )),
            }
        }
        added
    }
}

/// Start watching. `dirs` are the vault's directories from the first sync.
pub fn spawn(
    core: Handle,
    root: PathBuf,
    scan: ScanOptions,
    dirs: Vec<String>,
    opts: WatchOptions,
    log: Log,
) -> notify::Result<()> {
    let (tx, rx) = mpsc::channel::<notify::Result<Event>>();
    let watcher = notify::recommended_watcher(move |res| {
        let _ = tx.send(res);
    })?;
    let mut w = Watched {
        watcher,
        root: root.clone(),
        dirs: BTreeSet::new(),
    };
    let n = w.reconcile(&dirs, &log);
    log.line(&format!("[watch] watching {n} directories"));
    std::thread::Builder::new()
        .name("vaultdb-watch".into())
        .spawn(move || {
            loop {
                let mut pending = Pending::Nothing;
                match rx.recv_timeout(opts.periodic) {
                    Ok(Ok(ev)) => pending.add(&ev, &root, &scan, &w.dirs),
                    Ok(Err(e)) => {
                        log.line(&format!("[watch] {e}"));
                        pending.vault();
                    }
                    // The periodic sync, for whatever events cannot show.
                    Err(RecvTimeoutError::Timeout) => pending.vault(),
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                if matches!(pending, Pending::Nothing) {
                    continue;
                }
                // Let the burst settle.
                let first = Instant::now();
                loop {
                    match rx.recv_timeout(opts.quiet) {
                        Ok(r) => {
                            match r {
                                Ok(ev) => pending.add(&ev, &root, &scan, &w.dirs),
                                Err(e) => {
                                    log.line(&format!("[watch] {e}"));
                                    pending.vault();
                                }
                            }
                            if first.elapsed() >= opts.max_delay {
                                break;
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => break,
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
                let report = |r: &vaultdb_index::SyncReport| {
                    if r.added + r.updated + r.removed > 0 {
                        log.line(&format!(
                            "[watch] synced: {} added, {} updated, {} removed ({} ms)",
                            r.added, r.updated, r.removed, r.elapsed_ms
                        ));
                    }
                };
                if let Pending::Files(files) = pending {
                    // Usually VaultDB's own writes, already indexed: a stat each.
                    let files: Vec<String> = files.into_iter().collect();
                    match core.call_blocking(move |v| v.sync_paths(&files)) {
                        None => return,
                        Some(Ok(r)) => report(&r),
                        Some(Err(e)) => log.line(&format!("[watch] sync failed: {e}")),
                    }
                    continue;
                }
                // Sync until no new directory appeared during the sync.
                for _ in 0..5 {
                    let Some(result) = core.call_blocking(|v| v.sync(false)) else {
                        return;
                    };
                    match result {
                        Ok(r) => {
                            report(&r);
                            if w.reconcile(&r.dirs, &log) == 0 {
                                break;
                            }
                        }
                        Err(e) => {
                            log.line(&format!("[watch] sync failed: {e}"));
                            break;
                        }
                    }
                }
            }
        })?;
    Ok(())
}
