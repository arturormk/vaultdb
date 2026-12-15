//! One thread owns the engine (its SQLite connection is not shared across
//! threads). MCP, the JSON API and the file watcher all send it jobs through a
//! [`Handle`], so they share one engine (C19) and writes are serialized.

use std::path::{Path, PathBuf};
use std::sync::mpsc;

use vaultdb_engine::{Options, Vault};
use vaultdb_index::SyncReport;

type Job = Box<dyn FnOnce(&mut Vault) + Send>;

#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Job>,
    /// The number of syncs the engine has completed: it changes after
    /// every sync (a write's or the watcher's), which is when the change
    /// log may have grown. Long polls wait on it.
    syncs: tokio::sync::watch::Receiver<u64>,
}

impl Handle {
    /// Run `f` on the engine thread and wait for its result (async callers).
    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Vault) -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Box::new(move |v| {
                let _ = tx.send(f(v));
            }))
            .expect("engine thread stopped");
        rx.await.expect("engine thread dropped a reply")
    }

    /// Something to wait on for the next sync.
    pub fn syncs(&self) -> tokio::sync::watch::Receiver<u64> {
        self.syncs.clone()
    }

    /// Same, for plain threads (the watcher).
    pub fn call_blocking<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Vault) -> T + Send + 'static,
    ) -> Option<T> {
        let (tx, rx) = mpsc::channel();
        self.tx
            .send(Box::new(move |v| {
                let _ = tx.send(f(v));
            }))
            .ok()?;
        rx.recv().ok()
    }
}

/// Open the vault, bring its index up to date, and serve jobs on a dedicated
/// thread. Returns the vault's canonical root and the first sync's report.
pub fn start(
    root: &Path,
    opts: Options,
) -> Result<(Handle, PathBuf, SyncReport), vaultdb_engine::Error> {
    let root = root.to_path_buf();
    let (tx, rx) = mpsc::channel::<Job>();
    let (ready_tx, ready_rx) = mpsc::channel();
    let (syncs_tx, syncs) = tokio::sync::watch::channel(0u64);
    std::thread::Builder::new()
        .name("vaultdb-engine".into())
        .spawn(move || {
            let opened = Vault::open(&root, opts).and_then(|mut v| v.sync(false).map(|r| (v, r)));
            let mut vault = match opened {
                Ok((v, r)) => {
                    let _ = ready_tx.send(Ok((v.root().to_path_buf(), r)));
                    v
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e));
                    return;
                }
            };
            for job in rx {
                job(&mut vault);
                let n = vault.syncs();
                if n != *syncs_tx.borrow() {
                    syncs_tx.send_replace(n);
                }
            }
        })
        .map_err(|e| vaultdb_engine::Error::Io {
            path: "engine thread".into(),
            source: e,
        })?;
    let (root, report) = ready_rx.recv().expect("engine thread failed to start")?;
    Ok((Handle { tx, syncs }, root, report))
}
