//! Filesystem primitives for verified writes.
//!
//! The important one is [`exchange`]: on Linux, `renameat2(RENAME_EXCHANGE)`
//! swaps two paths atomically, so the file a write displaces is never unlinked:
//! whatever was at the target when the swap happened ends up at the temp path,
//! where it can be hashed and kept or restored (D4). Elsewhere, and on
//! filesystems without it (NFS, SMB, many FUSE), it reports `Unsupported` and
//! callers fall back to a checked rename.

use std::fs::{File, OpenOptions};
use std::io::{self, Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Content and revision of a file; `None` if it does not exist.
pub fn read_rev(path: &Path) -> io::Result<Option<(Vec<u8>, String)>> {
    match std::fs::read(path) {
        Ok(b) => {
            let r = vaultdb_core::revision(&b);
            Ok(Some((b, r)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Revision of a file, streamed (it may be large); `None` if it does not exist.
pub fn file_rev(path: &Path) -> io::Result<Option<String>> {
    let mut f = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        match f.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => {
                h.update(&buf[..n]);
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(Some(format!("blake3:{}", h.finalize().to_hex())))
}

/// Everything in an open file, from the start.
pub fn read_fd(f: &mut File) -> io::Result<Vec<u8>> {
    f.seek(io::SeekFrom::Start(0))?;
    let mut b = Vec::new();
    f.read_to_end(&mut b)?;
    Ok(b)
}

#[cfg(target_os = "linux")]
fn renameat2(a: &Path, b: &Path, flags: libc::c_uint) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;
    let c = |p: &Path| {
        CString::new(p.as_os_str().as_bytes())
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
    };
    let (a, b) = (c(a)?, c(b)?);
    // SAFETY: valid NUL-terminated paths; AT_FDCWD resolves them like rename(2).
    let r = unsafe {
        libc::renameat2(
            libc::AT_FDCWD,
            a.as_ptr(),
            libc::AT_FDCWD,
            b.as_ptr(),
            flags,
        )
    };
    if r == 0 {
        return Ok(());
    }
    let e = io::Error::last_os_error();
    match e.raw_os_error() {
        Some(libc::EINVAL) | Some(libc::ENOSYS) | Some(libc::EOPNOTSUPP) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("renameat2 not supported here: {e}"),
        )),
        _ => Err(e),
    }
}

/// Atomically swap two existing paths (same filesystem).
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    {
        renameat2(a, b, libc::RENAME_EXCHANGE)
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (a, b);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "RENAME_EXCHANGE is Linux-only",
        ))
    }
}

/// Rename that fails with `AlreadyExists` instead of replacing the target.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    match renameat2(from, to, libc::RENAME_NOREPLACE) {
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {}
        other => return other,
    }
    // Portable no-replace: a hard link fails if the target exists.
    std::fs::hard_link(from, to)?;
    std::fs::remove_file(from)
}

pub fn fsync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
        Ok(())
    }
}

pub fn parent(p: &Path) -> &Path {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    }
}

/// Create `path` (must not exist) with `bytes`, fsynced. Copies permissions from
/// `like` when given, so a replacement keeps the original's mode.
///
/// With `like`, the file is created with that mode from the start (never
/// readable more widely than the original, even briefly); otherwise with the
/// default mode, as any new file.
pub fn write_new(path: &Path, bytes: &[u8], like: Option<&Path>) -> io::Result<()> {
    let like = like.and_then(|l| std::fs::metadata(l).ok());
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        if let Some(m) = &like {
            // The umask can only narrow this; set_permissions below restores it exactly.
            opts.mode(m.permissions().mode() & 0o7777);
        }
    }
    let mut f = opts.open(path)?;
    if let Some(m) = like {
        f.set_permissions(m.permissions())?;
    }
    f.write_all(bytes)?;
    f.sync_all()
}

/// Move the file `from` to `to` (which must not exist), fsynced, with the
/// permissions of `like` when given, and check that it is at `revision`.
/// Across filesystems it is copied, then removed. `from` is gone afterwards.
pub fn place_new(from: &Path, to: &Path, like: Option<&Path>, revision: &str) -> io::Result<()> {
    match rename_noreplace(from, to) {
        Ok(()) => {}
        #[cfg(unix)]
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            let mut src = File::open(from)?;
            let mut dst = OpenOptions::new().write(true).create_new(true).open(to)?;
            io::copy(&mut src, &mut dst)?;
            std::fs::remove_file(from)?;
        }
        Err(e) => return Err(e),
    }
    let f = File::open(to)?;
    if let Some(m) = like.and_then(|l| std::fs::metadata(l).ok()) {
        f.set_permissions(m.permissions())?;
    }
    f.sync_all()?;
    let found = file_rev(to)?;
    if found.as_deref() != Some(revision) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            format!(
                "the staged content changed: expected {revision}, found {}",
                found.unwrap_or_else(|| "nothing".into())
            ),
        ));
    }
    Ok(())
}

static TMP: AtomicU64 = AtomicU64::new(0);

/// A temp path beside `path` (same directory, so same filesystem). The
/// `.vaultdb-*.tmp` name marks it as VaultDB's (C24).
pub fn temp_for(path: &Path) -> PathBuf {
    let n = TMP.fetch_add(1, Ordering::Relaxed);
    parent(path).join(format!(".vaultdb-{}-{n}.tmp", std::process::id()))
}

/// UTC timestamp like `20261213T192501Z`.
pub fn now_stamp() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64);
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let (y, m, d) = civil_from_days(days);
    format!(
        "{y:04}{m:02}{d:02}T{:02}{:02}{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// `Name.conflict.<UTC>.md` beside `path` (§18.3), unique with a counter.
pub fn conflict_path(path: &Path) -> PathBuf {
    let stem = path
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let ext = path
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let ts = now_stamp();
    (0..)
        .map(|n| {
            let suffix = if n == 0 {
                String::new()
            } else {
                format!("-{n}")
            };
            parent(path).join(format!("{stem}.conflict.{ts}{suffix}{ext}"))
        })
        .find(|p| !p.exists())
        .expect("unbounded")
}

/// Move `from` to a fresh conflict copy of `path`; returns the copy's path.
pub fn keep_as_conflict(from: &Path, path: &Path) -> io::Result<PathBuf> {
    loop {
        let c = conflict_path(path);
        match rename_noreplace(from, &c) {
            Ok(()) => return Ok(c),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e),
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn stamp_shape() {
        let s = super::now_stamp();
        assert_eq!(s.len(), 16);
        assert!(s.ends_with('Z') && s.as_bytes()[8] == b'T');
        assert_eq!(super::civil_from_days(0), (1970, 1, 1));
        assert_eq!(super::civil_from_days(20_801), (2026, 12, 14));
    }
}
