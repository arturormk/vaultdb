//! VaultDB writes (D4).
//!
//! - [`verified::replace`]: replace a file only if it is still at the expected
//!   revision; never lose an external save, never report a failure as success.
//! - [`verified::create`]: create a file that must not exist.
//! - [`VaultLock`]: serializes VaultDB's own writers (`flock` on
//!   `.vaultdb/locks/write.lock`). External programs do not take it; the
//!   revision checks are what protect against them.
//! - [`yaml_value`]: JSON value → frontmatter value for property edits.
//!
//! Multi-file transactions (journal and recovery, spike 4) come later.

pub mod fsx;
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
        std::fs::create_dir_all(&dir)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(dir.join("write.lock"))?;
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
