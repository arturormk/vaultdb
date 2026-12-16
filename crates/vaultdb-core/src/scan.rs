//! Walking a vault (§6): every file is listed, Markdown or not.
//!
//! Hidden directories (name starting with `.`) are skipped unless their name
//! is on the include list, which by default holds only `.agents` (agent
//! instructions, §26). So `.obsidian`, `.trash`, `.git`, caches and the like
//! are left out without naming them, as Obsidian does. VaultDB's own `.vaultdb`
//! is never included. Hidden *files* are listed like any other file.

use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use crate::{Error, Result, io_err};

/// Hidden directory names included by default.
pub const DEFAULT_INCLUDE_HIDDEN: &[&str] = &[".agents"];

/// Non-hidden directory names skipped by default.
pub const DEFAULT_EXCLUDES: &[&str] = &["node_modules", "__pycache__"];

/// VaultDB's operational directory: never part of the vault's content.
pub const OPS_DIR: &str = ".vaultdb";

#[derive(Debug, Clone)]
pub struct ScanOptions {
    /// Hidden directory names to include (exact match on one path component,
    /// at any depth). Every other hidden directory is skipped.
    pub include_hidden: Vec<String>,
    /// Other directory names to skip (exact match, at any depth).
    pub exclude_dirs: Vec<String>,
}

impl Default for ScanOptions {
    fn default() -> Self {
        ScanOptions {
            include_hidden: DEFAULT_INCLUDE_HIDDEN
                .iter()
                .map(|s| s.to_string())
                .collect(),
            exclude_dirs: DEFAULT_EXCLUDES.iter().map(|s| s.to_string()).collect(),
        }
    }
}

impl ScanOptions {
    /// Is a directory with this name part of the vault?
    pub fn includes_dir(&self, name: &str) -> bool {
        if name == OPS_DIR {
            false
        } else if name.starts_with('.') {
            self.include_hidden.iter().any(|x| x == name)
        } else {
            !self.exclude_dirs.iter().any(|x| x == name)
        }
    }

    /// Is every directory of this vault-relative file path part of the vault?
    pub fn includes_path(&self, rel: &str) -> bool {
        let mut parts: Vec<&str> = rel.split('/').collect();
        parts.pop();
        parts.iter().all(|d| self.includes_dir(d))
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
    /// Every directory that is part of the vault, vault-relative (`""` is the
    /// root), sorted: what a watcher must watch.
    pub dirs: Vec<String>,
}

/// `Name.conflict.<UTC>.md` copies made by VaultDB (§18.3). They are files of
/// the vault but not documents.
pub fn is_conflict_copy(path: &str) -> bool {
    path.rsplit('/')
        .next()
        .unwrap_or(path)
        .contains(".conflict.")
}

/// VaultDB's own temp files (`.vaultdb-*.tmp`, beside the files being
/// written): never part of the vault, even while they exist.
pub fn is_temp(name: &str) -> bool {
    name.starts_with(".vaultdb-") && name.ends_with(".tmp")
}

/// One file, as [`scan`] would list it: `None` when `rel` is not a file
/// [`scan`] lists (missing, in a folder that is not part of the vault,
/// reached through a symbolic link, a symbolic link itself, or a temporary
/// file).
pub fn stat_file(root: &Path, rel: &str, opts: &ScanOptions) -> std::io::Result<Option<FileEntry>> {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    if rel.is_empty() || is_temp(name) || !opts.includes_path(rel) {
        return Ok(None);
    }
    let mut at = root.to_path_buf();
    let parts: Vec<&str> = rel.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        if matches!(*part, "" | "." | "..") {
            return Ok(None);
        }
        at.push(part);
        let md = match std::fs::symlink_metadata(&at) {
            Ok(m) => m,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) if e.raw_os_error() == Some(20) => return Ok(None), // ENOTDIR
            Err(e) => return Err(e),
        };
        let last = i + 1 == parts.len();
        let ok = if last {
            md.file_type().is_file()
        } else {
            md.file_type().is_dir()
        };
        if !ok {
            return Ok(None);
        }
        if last {
            let mtime_ns = md
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos() as i64);
            return Ok(Some(FileEntry {
                path: rel.to_string(),
                size: md.len(),
                mtime_ns,
            }));
        }
    }
    Ok(None)
}

/// List every file under `root`. Symbolic links are not followed.
pub fn scan(root: &Path, opts: &ScanOptions) -> Result<Scan> {
    if !root.is_dir() {
        return Err(Error::NotADirectory(root.display().to_string()));
    }
    let mut files = Vec::new();
    let mut errors = Vec::new();
    let mut dirs = Vec::new();
    let mut stack: Vec<PathBuf> = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rel = dir.strip_prefix(root).unwrap_or(&dir);
        dirs.push(
            rel.components()
                .map(|c| c.as_os_str().to_string_lossy())
                .collect::<Vec<_>>()
                .join("/"),
        );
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
                if opts.includes_dir(&name) {
                    stack.push(path);
                }
            } else if ft.is_file() && !is_temp(&name) {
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
    dirs.sort();
    Ok(Scan {
        files,
        errors,
        dirs,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hidden_directories_only_when_included() {
        let root = std::env::temp_dir().join(format!("vaultdb-scan-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for f in [
            "Note.md",
            ".hidden-file.md",
            ".vaultdb-20261214T000000Z-1-0-3.tmp",
            "Projects/.vaultdb-7-2.tmp",
            ".agents/AGENTS.md",
            "Projects/.agents/AGENTS.md",
            ".obsidian/app.json",
            ".pytest_cache/README.md",
            "Projects/.git/HEAD",
            ".vaultdb/index.sqlite",
            "node_modules/pkg/README.md",
            "tools/__pycache__/mod.cpython-312.pyc",
        ] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, "x").unwrap();
        }
        let paths = |o: &ScanOptions| {
            scan(&root, o)
                .unwrap()
                .files
                .into_iter()
                .map(|f| f.path)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            paths(&ScanOptions::default()),
            [
                ".agents/AGENTS.md",
                ".hidden-file.md",
                "Note.md",
                "Projects/.agents/AGENTS.md"
            ]
        );
        assert_eq!(
            scan(&root, &ScanOptions::default()).unwrap().dirs,
            ["", ".agents", "Projects", "Projects/.agents", "tools"]
        );
        // `.vaultdb` stays out even when asked for; an empty list hides all.
        let o = ScanOptions {
            include_hidden: vec![".pytest_cache".into(), ".vaultdb".into()],
            exclude_dirs: vec![],
        };
        assert_eq!(
            paths(&o),
            [
                ".hidden-file.md",
                ".pytest_cache/README.md",
                "Note.md",
                "node_modules/pkg/README.md",
                "tools/__pycache__/mod.cpython-312.pyc",
            ]
        );
        assert!(o.includes_path("a/.pytest_cache/b.md") && !o.includes_path(".vaultdb/x.md"));
        assert!(!ScanOptions::default().includes_path("x/.obsidian/y.md"));
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn conflict_copies() {
        assert!(is_conflict_copy(
            "Inventory/USB-C Adapter.conflict.20261213T192501Z.md"
        ));
        assert!(!is_conflict_copy("Notes/Conflict resolution.md"));
        assert!(!is_conflict_copy("Notes/conflict.md"));
    }

    /// `stat_file` agrees with `scan` on every path, listed or not.
    #[test]
    fn stat_file_agrees_with_scan() {
        let root = std::env::temp_dir().join(format!("vaultdb-stat-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        for f in [
            "Note.md",
            "A/B/deep.md",
            ".agents/AGENTS.md",
            ".obsidian/app.json",
            "node_modules/x.md",
            "A/.vaultdb-1-2.tmp",
            ".vaultdb/index.sqlite",
        ] {
            let p = root.join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(&p, f).unwrap();
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("A"), root.join("L")).unwrap();
            std::os::unix::fs::symlink(root.join("Note.md"), root.join("link.md")).unwrap();
        }
        let opts = ScanOptions::default();
        let listed = scan(&root, &opts).unwrap().files;
        for f in &listed {
            assert_eq!(stat_file(&root, &f.path, &opts).unwrap().as_ref(), Some(f));
        }
        for rel in [
            ".agents/AGENTS.md",
            ".obsidian/app.json",
            "node_modules/x.md",
            "A/.vaultdb-1-2.tmp",
            ".vaultdb/index.sqlite",
            "L/B/deep.md",
            "link.md",
            "A",
            "Note.md/x",
            "missing.md",
            "A/../Note.md",
            "",
        ] {
            let want = listed.iter().find(|f| f.path == rel);
            assert_eq!(
                stat_file(&root, rel, &opts).unwrap().as_ref(),
                want,
                "{rel}"
            );
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
