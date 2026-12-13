//! Filesystem primitives for verified writes (Linux).
//!
//! The important one is [`exchange`]: `renameat2(RENAME_EXCHANGE)` swaps two
//! paths atomically, so the file a write displaces is never unlinked. Whatever
//! was at the target when the swap happened ends up at the temp path, where it can
//! be hashed and kept or restored.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

pub type R<T> = Result<T, Box<dyn std::error::Error>>;

/// Revision of some content: `blake3:<hex>`.
pub fn rev(bytes: &[u8]) -> String {
    format!("blake3:{}", blake3::hash(bytes).to_hex())
}

/// Content and revision of a file, `None` if it does not exist.
pub fn read_rev(path: &Path) -> io::Result<Option<(Vec<u8>, String)>> {
    match std::fs::read(path) {
        Ok(b) => {
            let r = rev(&b);
            Ok(Some((b, r)))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Read everything from an open file, from the start.
pub fn read_fd(f: &mut File) -> io::Result<Vec<u8>> {
    use std::io::Seek;
    f.seek(io::SeekFrom::Start(0))?;
    let mut b = Vec::new();
    f.read_to_end(&mut b)?;
    Ok(b)
}

fn cpath(p: &Path) -> io::Result<CString> {
    CString::new(p.as_os_str().as_bytes())
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))
}

fn renameat2(a: &Path, b: &Path, flags: libc::c_uint) -> io::Result<()> {
    let (a, b) = (cpath(a)?, cpath(b)?);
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
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Atomically swap two existing paths (same filesystem).
pub fn exchange(a: &Path, b: &Path) -> io::Result<()> {
    renameat2(a, b, libc::RENAME_EXCHANGE)
}

/// Rename that fails with `AlreadyExists` instead of replacing the target.
pub fn rename_noreplace(from: &Path, to: &Path) -> io::Result<()> {
    renameat2(from, to, libc::RENAME_NOREPLACE)
}

/// Does this filesystem support `RENAME_EXCHANGE`? (NFS and many FUSE filesystems do not.)
pub fn supports_exchange(dir: &Path) -> bool {
    let a = dir.join(".vaultdb-probe-a.tmp");
    let b = dir.join(".vaultdb-probe-b.tmp");
    let ok = std::fs::write(&a, b"a").is_ok()
        && std::fs::write(&b, b"b").is_ok()
        && exchange(&a, &b).is_ok();
    let _ = std::fs::remove_file(&a);
    let _ = std::fs::remove_file(&b);
    ok
}

pub fn fsync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

pub fn parent(p: &Path) -> &Path {
    match p.parent() {
        Some(d) if !d.as_os_str().is_empty() => d,
        _ => Path::new("."),
    }
}

/// Create `path` (must not exist) with `bytes`, fsynced. Copies permissions from
/// `like` when given, so a replacement keeps the original's mode.
pub fn write_new(path: &Path, bytes: &[u8], like: Option<&Path>) -> io::Result<()> {
    let mut f = OpenOptions::new().write(true).create_new(true).open(path)?;
    f.write_all(bytes)?;
    if let Some(m) = like.and_then(|l| std::fs::metadata(l).ok()) {
        f.set_permissions(m.permissions())?;
    }
    f.sync_all()
}

/// Inode of the file currently at `path`.
pub fn ino(path: &Path) -> io::Result<u64> {
    Ok(std::fs::metadata(path)?.ino())
}

pub fn now_stamp() -> String {
    // UTC timestamp like 20261213T192501Z without a date crate.
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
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

/// `Name.conflict.<UTC>.md` beside `path` (§18.3), made unique with a counter.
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
    for n in 0.. {
        let suffix = if n == 0 {
            String::new()
        } else {
            format!("-{n}")
        };
        let p = parent(path).join(format!("{stem}.conflict.{ts}{suffix}{ext}"));
        if !p.exists() {
            return p;
        }
    }
    unreachable!()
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

// ---------------------------------------------------------------- inotify

/// Minimal inotify watcher on one directory, used to see how a program saves.
pub struct Watch {
    fd: libc::c_int,
}

impl Watch {
    pub fn new(dir: &Path) -> io::Result<Watch> {
        // SAFETY: plain syscalls; fd ownership kept in Watch and closed on drop.
        let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let c = cpath(dir)?;
        let mask = libc::IN_CREATE
            | libc::IN_DELETE
            | libc::IN_MODIFY
            | libc::IN_MOVED_FROM
            | libc::IN_MOVED_TO
            | libc::IN_CLOSE_WRITE
            | libc::IN_ATTRIB
            | libc::IN_OPEN;
        if unsafe { libc::inotify_add_watch(fd, c.as_ptr(), mask) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Watch { fd })
    }

    /// Drain pending events as `(event, file name)`.
    pub fn drain(&self) -> Vec<(String, String)> {
        let mut out = Vec::new();
        let mut buf = [0u8; 65536];
        loop {
            let n = unsafe { libc::read(self.fd, buf.as_mut_ptr().cast(), buf.len()) };
            if n <= 0 {
                break;
            }
            let mut i = 0usize;
            while i < n as usize {
                // SAFETY: the kernel writes whole inotify_event records into buf.
                let ev = unsafe {
                    std::ptr::read_unaligned(buf[i..].as_ptr() as *const libc::inotify_event)
                };
                let hdr = std::mem::size_of::<libc::inotify_event>();
                let name_bytes = &buf[i + hdr..i + hdr + ev.len as usize];
                let name =
                    String::from_utf8_lossy(name_bytes.split(|&b| b == 0).next().unwrap_or(b""))
                        .into_owned();
                out.push((mask_name(ev.mask).to_string(), name));
                i += hdr + ev.len as usize;
            }
        }
        out
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        unsafe { libc::close(self.fd) };
    }
}

fn mask_name(m: u32) -> &'static str {
    match m & !libc::IN_ISDIR {
        libc::IN_CREATE => "create",
        libc::IN_DELETE => "delete",
        libc::IN_MODIFY => "modify",
        libc::IN_MOVED_FROM => "moved_from",
        libc::IN_MOVED_TO => "moved_to",
        libc::IN_CLOSE_WRITE => "close_write",
        libc::IN_ATTRIB => "attrib",
        libc::IN_OPEN => "open",
        _ => "other",
    }
}

/// Summarize a raw event list for one file: collapse repeats.
pub fn summarize(events: &[(String, String)]) -> String {
    let mut out: Vec<String> = Vec::new();
    for (e, n) in events {
        let s = format!("{e}:{n}");
        if out.last() != Some(&s) {
            out.push(s);
        }
    }
    out.join(" ")
}
