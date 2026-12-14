//! Walking a vault (§6): every file is listed, Markdown or not, except in
//! excluded directories. Hidden directories are *not* excluded wholesale:
//! agent instructions may live in `.agents/` (§26).

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::{Error, Result, io_err};

/// Directory names skipped by default, at any depth: VaultDB's own state,
/// application state and version-control internals.
pub const DEFAULT_EXCLUDES: &[&str] = &[
    ".vaultdb",
    ".obsidian",
    ".trash",
    ".git",
    ".svn",
    ".hg",
    "node_modules",
];

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Directory names to skip (exact match on one path component).
    pub exclude_dirs: Vec<String>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            exclude_dirs: DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect(),
        }
    }
}

/// One file, with the metadata used to skip unchanged files cheaply (§18.1, §22).
#[derive(Debug, Clone, PartialEq)]
pub struct FileEntry {
    /// Vault-relative path with `/` separators: the file's identity (C3).
    pub path: String,
    pub size: u64,
    /// Modification time in nanoseconds since the Unix epoch.
    pub mtime_ns: i64,
}

impl FileEntry {
    pub fn is_markdown(&self) -> bool {
        self.path
            .rsplit_once('.')
            .is_some_and(|(_, ext)| ext.eq_ignore_ascii_case("md"))
    }
}

#[derive(Debug)]
pub struct Scan {
    /// Sorted by path.
    pub files: Vec<FileEntry>,
    /// Entries that could not be read (permission errors and the like).
    pub errors: Vec<String>,
}

/// `Name.conflict.<UTC>.md` copies made by VaultDB (§18.3). They are files of
/// the vault but not documents.
pub fn is_conflict_copy(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .unwrap_or(path)
        .contains(".conflict.")
}

/// List every file under `root`. Symbolic links are not followed.
pub fn scan(root: &Path, opts: &ScanOptions) -> Result<Scan> {
    if !root.is_dir() {
        return Err(Error::NotADirectory(root.display().to_string()));
    }
    let mut files = Vec::new();
    let mut errors = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match std::fs::read_dir(&dir) {
            Ok(rd) => rd,
            Err(e) => {
                errors.push(io_err(&dir, e).to_string());
                continue;
            }
        };
        for entry in rd {
            let entry = match entry {
                Ok(e) => e,
                Err(e) => {
                    errors.push(io_err(&dir, e).to_string());
                    continue;
                }
            };
            let path = entry.path();
            let Ok(ft) = entry.file_type() else { continue };
            let name = entry.file_name().to_string_lossy().into_owned();
            if ft.is_dir() {
                if !opts.exclude_dirs.contains(&name) {
                    stack.push(path);
                }
            } else if ft.is_file() {
                let md = match entry.metadata() {
                    Ok(m) => m,
                    Err(e) => {
                        errors.push(io_err(&path, e).to_string());
                        continue;
                    }
                };
                let mtime_ns = md
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_nanos() as i64);
                let rel = path.strip_prefix(root).unwrap_or(&path);
                let rel = rel
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy())
                    .collect::<Vec<_>>()
                    .join("/");
                files.push(FileEntry {
                    path: rel,
                    size: md.len(),
                    mtime_ns,
                });
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(Scan { files, errors })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conflict_copies() {
        assert!(is_conflict_copy(
            "Inventory/USB-C Adapter.conflict.20261213T192501Z.md"
        ));
        assert!(!is_conflict_copy("Notes/Conflict resolution.md"));
        assert!(!is_conflict_copy("Notes/conflict.md"));
    }
}
