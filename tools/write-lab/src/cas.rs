//! Single-file verified writes ("compare and swap"), in several strategies, so
//! the race harness can measure what each one loses.
//!
//! All strategies verify the expected revision first. They differ in what happens
//! when an external program writes between that check and the write itself:
//!
//! | strategy         | write                     | window check                               |
//! |------------------|---------------------------|--------------------------------------------|
//! | `inplace`        | truncate + write, same fd | none                                       |
//! | `inplace-checked`| same                      | after: fd inode == path inode (orphan)     |
//! | `rename`         | temp + rename             | none                                       |
//! | `rename-checked` | temp + rename             | before: path inode; after: re-read old fd  |
//! | `exchange`       | temp + RENAME_EXCHANGE    | after: hash the displaced file; swap back  |
//! | `verify-exchange`| temp, verify, EXCHANGE    | before: hash; after: hash displaced        |

use std::fs::{File, OpenOptions};
use std::io::{self, Seek, Write};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use crate::fsx::{self, rev};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Strategy {
    InPlace,
    InPlaceChecked,
    Rename,
    RenameChecked,
    Exchange,
    VerifyExchange,
}

pub const STRATEGIES: &[Strategy] = &[
    Strategy::InPlace,
    Strategy::InPlaceChecked,
    Strategy::Rename,
    Strategy::RenameChecked,
    Strategy::Exchange,
    Strategy::VerifyExchange,
];

impl Strategy {
    pub fn name(self) -> &'static str {
        match self {
            Strategy::InPlace => "inplace",
            Strategy::InPlaceChecked => "inplace-checked",
            Strategy::Rename => "rename",
            Strategy::RenameChecked => "rename-checked",
            Strategy::Exchange => "exchange",
            Strategy::VerifyExchange => "verify-exchange",
        }
    }
    pub fn parse(s: &str) -> Option<Strategy> {
        STRATEGIES.iter().copied().find(|x| x.name() == s)
    }
}

/// A file displaced by an exchange write, kept until a late check: an external
/// program that opened the old file before the swap may still write to it.
pub struct Displaced {
    pub tmp: PathBuf,
    pub target: PathBuf,
    file: File,
    rev: String,
}

impl Displaced {
    /// Re-hash the displaced file. Unchanged: delete it. Changed: a late external
    /// write landed on it; keep it as a conflict copy and return its path.
    pub fn finish(mut self) -> io::Result<Option<PathBuf>> {
        let now = fsx::read_fd(&mut self.file)?;
        if rev(&now) == self.rev {
            std::fs::remove_file(&self.tmp)?;
            Ok(None)
        } else {
            fsx::keep_as_conflict(&self.tmp, &self.target).map(Some)
        }
    }
}

pub enum Outcome {
    Committed(Option<Displaced>),
    /// Expected revision did not match. Nothing at the path was changed; the
    /// proposed content is kept as a conflict copy when the mismatch was only
    /// seen after the swap.
    Conflict(#[allow(dead_code)] Option<PathBuf>),
    /// The write went to an inode that is no longer at the path (an external
    /// rename replaced it). Our content is not visible: reported as a failure.
    Orphaned,
    /// Our content is at the path, but an external write that landed in the
    /// window was displaced; it is preserved as a conflict copy.
    DisplacedPreserved(#[allow(dead_code)] PathBuf),
}

static TMP: AtomicU64 = AtomicU64::new(0);

pub fn temp_for(path: &Path) -> PathBuf {
    let n = TMP.fetch_add(1, Ordering::Relaxed);
    fsx::parent(path).join(format!(".vaultdb-{}-{n}.tmp", std::process::id()))
}

pub fn write_verified(path: &Path, expected: &str, new: &[u8], s: Strategy) -> io::Result<Outcome> {
    match s {
        Strategy::InPlace | Strategy::InPlaceChecked => {
            inplace(path, expected, new, s == Strategy::InPlaceChecked)
        }
        Strategy::Rename | Strategy::RenameChecked => {
            renamed(path, expected, new, s == Strategy::RenameChecked)
        }
        Strategy::Exchange => exchanged(path, expected, new, false),
        Strategy::VerifyExchange => exchanged(path, expected, new, true),
    }
}

fn not_found_is_conflict(e: io::Error) -> io::Result<Outcome> {
    if e.kind() == io::ErrorKind::NotFound {
        Ok(Outcome::Conflict(None))
    } else {
        Err(e)
    }
}

fn inplace(path: &Path, expected: &str, new: &[u8], checked: bool) -> io::Result<Outcome> {
    let mut f = match OpenOptions::new().read(true).write(true).open(path) {
        Ok(f) => f,
        Err(e) => return not_found_is_conflict(e),
    };
    if rev(&fsx::read_fd(&mut f)?) != expected {
        return Ok(Outcome::Conflict(None));
    }
    f.set_len(0)?;
    f.seek(io::SeekFrom::Start(0))?;
    f.write_all(new)?;
    f.sync_all()?;
    if checked {
        match fsx::ino(path) {
            Ok(i) if i == f.metadata()?.ino() => {}
            _ => return Ok(Outcome::Orphaned),
        }
    }
    Ok(Outcome::Committed(None))
}

fn renamed(path: &Path, expected: &str, new: &[u8], checked: bool) -> io::Result<Outcome> {
    let mut old = match File::open(path) {
        Ok(f) => f,
        Err(e) => return not_found_is_conflict(e),
    };
    // Prepare (and fsync) the temp before verifying, to keep the window small.
    let tmp = temp_for(path);
    fsx::write_new(&tmp, new, Some(path))?;
    if rev(&fsx::read_fd(&mut old)?) != expected {
        std::fs::remove_file(&tmp)?;
        return Ok(Outcome::Conflict(None));
    }
    if checked && fsx::ino(path).ok() != Some(old.metadata()?.ino()) {
        std::fs::remove_file(&tmp)?;
        return Ok(Outcome::Conflict(None));
    }
    std::fs::rename(&tmp, path)?;
    fsx::fsync_dir(fsx::parent(path))?;
    if checked {
        let after = fsx::read_fd(&mut old)?;
        if rev(&after) != expected {
            let c = fsx::conflict_path(path);
            fsx::write_new(&c, &after, None)?;
            return Ok(Outcome::DisplacedPreserved(c));
        }
    }
    Ok(Outcome::Committed(None))
}

fn exchanged(path: &Path, expected: &str, new: &[u8], pre_verify: bool) -> io::Result<Outcome> {
    let tmp = temp_for(path);
    fsx::write_new(&tmp, new, Some(path))?;
    // Pre-check: most conflicts are caught here, before our content is visible.
    if pre_verify && fsx::read_rev(path)?.map(|x| x.1).as_deref() != Some(expected) {
        std::fs::remove_file(&tmp)?;
        return Ok(Outcome::Conflict(None));
    }
    if let Err(e) = fsx::exchange(&tmp, path) {
        std::fs::remove_file(&tmp)?;
        return not_found_is_conflict(e);
    }
    // `tmp` now holds whatever was at `path` at the instant of the swap.
    let mut file = File::open(&tmp)?;
    let displaced = fsx::read_fd(&mut file)?;
    if rev(&displaced) == expected {
        fsx::fsync_dir(fsx::parent(path))?;
        return Ok(Outcome::Committed(Some(Displaced {
            tmp,
            target: path.to_path_buf(),
            file,
            rev: expected.to_string(),
        })));
    }
    // Not what we verified: swap back. The external content returns to `path`;
    // our proposal (at `tmp` again) becomes the conflict copy.
    match fsx::exchange(&tmp, path) {
        Ok(()) => {}
        // Someone moved our file away (e.g. an editor's backup rename): put the
        // displaced content back if the path is still free, else keep it.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match fsx::rename_noreplace(&tmp, path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    fsx::keep_as_conflict(&tmp, path)?;
                }
                Err(e) => return Err(e),
            }
            fsx::fsync_dir(fsx::parent(path))?;
            let c = fsx::conflict_path(path);
            fsx::write_new(&c, new, None)?;
            return Ok(Outcome::Conflict(Some(c)));
        }
        Err(e) => return Err(e),
    }
    fsx::fsync_dir(fsx::parent(path))?;
    let copy = fsx::keep_as_conflict(&tmp, path)?;
    Ok(Outcome::Conflict(Some(copy)))
}
