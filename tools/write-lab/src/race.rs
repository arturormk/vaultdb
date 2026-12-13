//! Race harness: a VaultDB writer and an uncooperative external writer hammer
//! the same file. Measures how many external updates each write strategy loses
//! silently (gone from the file and from every conflict copy).
//!
//! The external writer appends a numbered line `ext N` on each save (read,
//! append, write). It never loses its own lines, so a missing line can only have
//! been displaced by a VaultDB write. VaultDB rewrites the first line,
//! `counter: K`, keeping the rest of the file.

use std::collections::BTreeSet;
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::cas::{Displaced, Outcome, Strategy, write_verified};
use crate::fsx::{self, R};

/// Random pause between VaultDB writes (uniform 0..max).
const VAULTDB_PAUSE_US: u64 = 2000;

#[derive(Clone, Copy, Debug)]
pub enum Writer {
    /// open(O_TRUNC) + one write: Obsidian, VS Code, `cp`, Python `open('w')`.
    InPlace,
    /// open(O_TRUNC) + three writes with pauses: a slow or chunked in-place writer.
    InPlaceSlow,
    /// temp + rename: vim/nvim (default), sed -i, rsync, Syncthing, atomic writers.
    Rename,
    /// rename the original to a backup, then create a new file (vim `backupcopy=no`).
    Backup,
}

pub const WRITERS: &[Writer] = &[
    Writer::InPlace,
    Writer::InPlaceSlow,
    Writer::Rename,
    Writer::Backup,
];

impl Writer {
    pub fn name(self) -> &'static str {
        match self {
            Writer::InPlace => "inplace",
            Writer::InPlaceSlow => "inplace-slow",
            Writer::Rename => "rename",
            Writer::Backup => "backup-rename",
        }
    }
    pub fn parse(s: &str) -> Option<Writer> {
        WRITERS.iter().copied().find(|x| x.name() == s)
    }
}

fn pause(rng: &mut u64, max_us: u64) {
    *rng ^= *rng << 13;
    *rng ^= *rng >> 7;
    *rng ^= *rng << 17;
    std::thread::sleep(Duration::from_micros(*rng % max_us));
}

fn external_write(w: Writer, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    match w {
        Writer::InPlace => std::fs::write(path, bytes),
        Writer::InPlaceSlow => {
            let mut f = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(path)?;
            for chunk in bytes.chunks(bytes.len().div_ceil(3).max(1)) {
                f.write_all(chunk)?;
                std::thread::sleep(Duration::from_micros(150));
            }
            Ok(())
        }
        Writer::Rename => {
            let tmp = fsx::parent(path).join("ext-writer.tmp");
            std::fs::write(&tmp, bytes)?;
            std::fs::rename(&tmp, path)
        }
        Writer::Backup => {
            let bak = fsx::parent(path).join("note.md~");
            std::fs::rename(path, &bak)?;
            std::fs::write(path, bytes)?;
            std::fs::remove_file(&bak)
        }
    }
}

#[derive(Default, Debug)]
pub struct Tally {
    pub ext_writes: u64,
    pub commits: u64,
    pub conflicts: u64,
    pub orphaned: u64,
    pub displaced_preserved: u64,
    pub late_preserved: u64,
    pub lost_preserved: u64,
    pub lost_silent: u64,
    /// Runs of consecutive silently lost lines: roughly, how many times content was lost.
    pub loss_events: u64,
}

fn tokens(text: &str, into: &mut BTreeSet<u64>) {
    for l in text.lines() {
        if let Some(n) = l.strip_prefix("ext ").and_then(|n| n.parse().ok()) {
            into.insert(n);
        }
    }
}

/// `ext_pause_us`: the external writer pauses uniform 0..max between saves.
pub fn run(dir: &Path, s: Strategy, w: Writer, dur: Duration, ext_pause_us: u64) -> R<Tally> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let path: PathBuf = dir.join("note.md");
    std::fs::write(&path, "counter: 0\n# Note\n")?;

    let stop = Arc::new(AtomicBool::new(false));
    let ext_n = Arc::new(AtomicU64::new(0));
    let ext = {
        let (stop, ext_n, path) = (stop.clone(), ext_n.clone(), path.clone());
        std::thread::spawn(move || {
            let mut rng = 0x9E3779B97F4A7C15u64;
            while !stop.load(Ordering::Relaxed) {
                let Ok(cur) = std::fs::read_to_string(&path) else {
                    continue;
                };
                let n = ext_n.load(Ordering::Relaxed) + 1;
                let next = format!("{cur}ext {n}\n");
                if external_write(w, &path, next.as_bytes()).is_ok() {
                    ext_n.store(n, Ordering::Relaxed);
                }
                pause(&mut rng, ext_pause_us);
            }
        })
    };

    let mut t = Tally::default();
    let mut pending: Vec<(Instant, Displaced)> = Vec::new();
    let mut rng = 0x2545F4914F6CDD1Du64;
    let mut k = 0u64;
    let t0 = Instant::now();
    let finish = |d: Displaced, t: &mut Tally| -> R<()> {
        if d.finish()?.is_some() {
            t.late_preserved += 1;
        }
        Ok(())
    };
    while t0.elapsed() < dur {
        let Ok(Some((bytes, r))) = fsx::read_rev(&path) else {
            continue;
        };
        let text = String::from_utf8_lossy(&bytes);
        k += 1;
        let rest = text.split_once('\n').map(|x| x.1).unwrap_or("");
        let new = format!("counter: {k}\n{rest}");
        match write_verified(&path, &r, new.as_bytes(), s)? {
            Outcome::Committed(d) => {
                t.commits += 1;
                if let Some(d) = d {
                    pending.push((Instant::now(), d));
                }
            }
            Outcome::Conflict(_) => t.conflicts += 1,
            Outcome::Orphaned => t.orphaned += 1,
            Outcome::DisplacedPreserved(_) => t.displaced_preserved += 1,
        }
        // Late check after a 20 ms grace period.
        while pending
            .first()
            .is_some_and(|(at, _)| at.elapsed() > Duration::from_millis(20))
        {
            let (_, d) = pending.remove(0);
            finish(d, &mut t)?;
        }
        pause(&mut rng, VAULTDB_PAUSE_US);
    }
    stop.store(true, Ordering::Relaxed);
    ext.join().map_err(|_| "external writer panicked")?;
    std::thread::sleep(Duration::from_millis(20));
    for (_, d) in pending {
        finish(d, &mut t)?;
    }

    t.ext_writes = ext_n.load(Ordering::Relaxed);
    let mut final_set = BTreeSet::new();
    tokens(&std::fs::read_to_string(&path)?, &mut final_set);
    let mut copies = BTreeSet::new();
    for e in std::fs::read_dir(dir)?.flatten() {
        if e.file_name().to_string_lossy().contains(".conflict.") {
            tokens(&std::fs::read_to_string(e.path())?, &mut copies);
        }
    }
    let mut in_run = false;
    for n in 1..=t.ext_writes {
        let silent = !final_set.contains(&n) && !copies.contains(&n);
        if !final_set.contains(&n) && copies.contains(&n) {
            t.lost_preserved += 1;
        }
        if silent {
            t.lost_silent += 1;
            if !in_run {
                t.loss_events += 1;
            }
        }
        in_run = silent;
    }
    Ok(t)
}
