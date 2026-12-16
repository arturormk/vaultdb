//! VaultDB writes (D4).
//!
//! - [`verified::replace`]: replace a file only if it is still at the expected
//!   revision; never lose an external save, never report a failure as success.
//! - [`verified::create`]: create a file that must not exist.
//! - [`VaultLock`]: serializes VaultDB's own writers (`flock` on
//!   `.vaultdb/locks/write.lock`). External programs do not take it; the
//!   revision checks are what protect against them.
//! - [`txn`]: multi-file transactions with a journal and crash recovery
//!   (spike 4): renames, moves and deletes that update links elsewhere.
//! - [`yaml_value`]: JSON value → frontmatter value for property edits.

pub mod copies;
pub mod fsx;
pub mod txn;
pub mod verified;

pub use vaultdb_frontmatter::{Op, Value, edit_all};
pub use verified::{Outcome, create, replace};

use std::fs::{File, OpenOptions};
use std::io;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::Value as Json;

/// The vault write lock, held until dropped.
pub struct VaultLock {
    _file: File,
}

impl VaultLock {
    /// Take the lock in `ops_dir/locks/write.lock`, waiting up to `timeout`.
    pub fn acquire(ops_dir: &Path, timeout: Duration) -> io::Result<VaultLock> {
        let dir = ops_dir.join("locks");
        // Never follow a symlink planted at any step to the lock file: check
        // each directory before creating anything inside it.
        for p in [ops_dir, dir.as_path()] {
            match std::fs::symlink_metadata(p) {
                Ok(m) if m.file_type().is_symlink() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("{} is a symbolic link", p.display()),
                    ));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => std::fs::create_dir_all(p)?,
                Err(e) => return Err(e),
            }
        }
        let mut opts = OpenOptions::new();
        opts.create(true).truncate(false).write(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW).mode(0o600);
        }
        let file = opts.open(dir.join("write.lock"))?;
        let start = Instant::now();
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(VaultLock { _file: file }),
                Err(std::fs::TryLockError::WouldBlock) if start.elapsed() < timeout => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(std::fs::TryLockError::WouldBlock) => {
                    return Err(io::Error::new(
                        io::ErrorKind::WouldBlock,
                        "another VaultDB process is writing to this vault",
                    ));
                }
                Err(std::fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }
}

/// A JSON value as a frontmatter value: strings stay strings (written quoted
/// when YAML would read them otherwise), numbers and booleans stay typed.
pub fn yaml_value(j: &Json) -> Result<Value, String> {
    Ok(match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().ok_or("number out of range")?),
        },
        Json::String(s) => Value::str(s.clone()),
        Json::Array(a) => Value::List(a.iter().map(yaml_value).collect::<Result<_, _>>()?),
        Json::Object(o) => Value::Map(
            o.iter()
                .map(|(k, v)| Ok((k.clone(), yaml_value(v)?)))
                .collect::<Result<_, String>>()?,
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_is_exclusive_and_released_on_drop() {
        let d = std::env::temp_dir().join(format!("vaultdb-lock-{}", std::process::id()));
        let a = VaultLock::acquire(&d, Duration::ZERO).unwrap();
        // flock is per open file: a second open in the same process conflicts too.
        let e = VaultLock::acquire(&d, Duration::from_millis(20))
            .err()
            .unwrap();
        assert_eq!(e.kind(), io::ErrorKind::WouldBlock);
        drop(a);
        VaultLock::acquire(&d, Duration::ZERO).unwrap();
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn lock_never_follows_symlinks() {
        let base = std::env::temp_dir().join(format!("vaultdb-lock-link-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let elsewhere = base.join("elsewhere");
        std::fs::create_dir_all(&elsewhere).unwrap();
        // A symlinked ops dir, a symlinked locks dir, a symlinked lock file.
        std::os::unix::fs::symlink(&elsewhere, base.join("ops1")).unwrap();
        assert!(VaultLock::acquire(&base.join("ops1"), Duration::ZERO).is_err());
        std::fs::create_dir_all(base.join("ops2")).unwrap();
        std::os::unix::fs::symlink(&elsewhere, base.join("ops2/locks")).unwrap();
        assert!(VaultLock::acquire(&base.join("ops2"), Duration::ZERO).is_err());
        std::fs::create_dir_all(base.join("ops3/locks")).unwrap();
        std::os::unix::fs::symlink(elsewhere.join("target"), base.join("ops3/locks/write.lock"))
            .unwrap();
        assert!(VaultLock::acquire(&base.join("ops3"), Duration::ZERO).is_err());
        assert_eq!(std::fs::read_dir(&elsewhere).unwrap().count(), 0);
        std::fs::remove_dir_all(&base).unwrap();
    }

    #[test]
    fn json_to_yaml_values() {
        let v = yaml_value(&serde_json::json!({"n": 2, "f": 1.5, "s": "2", "l": [true, null]}))
            .unwrap();
        let Value::Map(m) = v else { panic!() };
        assert!(m.contains(&("n".into(), Value::Int(2))));
        assert!(m.contains(&("s".into(), Value::str("2"))));
        assert!(m.contains(&(
            "l".into(),
            Value::List(vec![Value::Bool(true), Value::Null])
        )));
    }
}
