//! Verified single-file writes (D4).
//!
//! [`replace`] is *verify-exchange*: write and fsync a temp beside the target,
//! check the expected revision, swap the temp in with `RENAME_EXCHANGE`, then
//! hash what was displaced. If the displaced content is not what was verified
//! (an external program wrote in the window), the swap is undone and our
//! proposal is kept as a conflict copy: an external save is never lost and a
//! failed write is never reported as success (C12, C14).
//!
//! Where `RENAME_EXCHANGE` is unavailable the fallback is a *checked rename*:
//! the same checks, but an external write landing in the instant between the
//! last check and the rename is detected only after the fact (it is then kept
//! as a conflict copy and reported). Spike 4 measured this window.

use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::copies::Holds;
use crate::fsx;
use vaultdb_core::revision;

/// How long a displaced file is kept before its late re-check: a program that
/// opened the old file just before the swap may still be writing to it.
pub const GRACE: Duration = Duration::from_millis(20);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The new content is at the path.
    Committed {
        /// A late external write to the displaced file, kept as a conflict
        /// copy. Our content is in place, but the user should look at this.
        preserved: Option<PathBuf>,
        /// True when the checked-rename fallback was used.
        fallback: bool,
    },
    /// The file was not at the expected revision. Nothing at the path was
    /// changed by us. If the mismatch was seen only after the swap, the
    /// proposed content is kept as a conflict copy.
    Conflict {
        current: Option<String>,
        proposal: Option<PathBuf>,
    },
}

/// Replace the file at `path`, which must be at revision `expected`.
pub fn replace(path: &Path, expected: &str, new: &[u8]) -> io::Result<Outcome> {
    let tmp = fsx::temp_for(path);
    fsx::write_new(&tmp, new, Some(path))?;
    let result = replace_with_temp(path, &tmp, expected, new);
    // Whatever happened, no temp is left behind (a kept copy was renamed away).
    if tmp.exists() {
        let _ = std::fs::remove_file(&tmp);
    }
    result
}

fn current_rev(path: &Path) -> io::Result<Option<String>> {
    Ok(fsx::read_rev(path)?.map(|x| x.1))
}

fn replace_with_temp(path: &Path, tmp: &Path, expected: &str, new: &[u8]) -> io::Result<Outcome> {
    // Pre-check: most conflicts are caught here, before our content is visible.
    let before = current_rev(path)?;
    if before.as_deref() != Some(expected) {
        return Ok(Outcome::Conflict {
            current: before,
            proposal: None,
        });
    }
    #[cfg(test)]
    tests::hook(tests::Point::BeforeSwap, path, tmp);
    match fsx::exchange(tmp, path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::Unsupported => {
            return checked_rename(path, tmp, expected);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Outcome::Conflict {
                current: current_rev(path)?,
                proposal: None,
            });
        }
        Err(e) => return Err(e),
    }
    // `tmp` now holds whatever was at `path` at the instant of the swap.
    let mut file = File::open(tmp)?;
    let displaced = fsx::read_fd(&mut file)?;
    if revision(&displaced) == expected {
        fsx::fsync_dir(fsx::parent(path))?;
        // Late check: did anything write to the old file after the swap?
        std::thread::sleep(GRACE);
        #[cfg(test)]
        tests::hook(tests::Point::DuringGrace, path, tmp);
        let now = fsx::read_fd(&mut file)?;
        let preserved = if revision(&now) == expected {
            None
        } else {
            let c = fsx::keep_as_conflict(tmp, path)?;
            crate::copies::note(&c, Holds::Other);
            Some(c)
        };
        return Ok(Outcome::Committed {
            preserved,
            fallback: false,
        });
    }
    // Not what we verified: swap back. The external content returns to `path`;
    // our proposal (at `tmp` again) becomes the conflict copy.
    match fsx::exchange(tmp, path) {
        Ok(()) => {}
        // Someone moved our file away (an editor's backup rename): put the
        // displaced content back if the path is still free, else keep it too.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match fsx::rename_noreplace(tmp, path) {
                Ok(()) => {}
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let d = fsx::keep_as_conflict(tmp, path)?;
                    crate::copies::note(&d, Holds::Other);
                }
                Err(e) => return Err(e),
            }
            fsx::fsync_dir(fsx::parent(path))?;
            let c = fsx::conflict_path(path);
            fsx::write_new(&c, new, Some(path))?;
            crate::copies::note(&c, Holds::Yours);
            return Ok(Outcome::Conflict {
                current: current_rev(path)?,
                proposal: Some(c),
            });
        }
        Err(e) => return Err(e),
    }
    fsx::fsync_dir(fsx::parent(path))?;
    let copy = fsx::keep_as_conflict(tmp, path)?;
    crate::copies::note(&copy, Holds::Yours);
    Ok(Outcome::Conflict {
        current: current_rev(path)?,
        proposal: Some(copy),
    })
}

/// Fallback without `RENAME_EXCHANGE`: keep the old file open, rename over it,
/// then re-read the old file through the open handle.
fn checked_rename(path: &Path, tmp: &Path, expected: &str) -> io::Result<Outcome> {
    let mut old = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            return Ok(Outcome::Conflict {
                current: None,
                proposal: None,
            });
        }
        Err(e) => return Err(e),
    };
    let seen = fsx::read_fd(&mut old)?;
    if revision(&seen) != expected {
        return Ok(Outcome::Conflict {
            current: Some(revision(&seen)),
            proposal: None,
        });
    }
    std::fs::rename(tmp, path)?;
    fsx::fsync_dir(fsx::parent(path))?;
    std::thread::sleep(GRACE);
    let after = fsx::read_fd(&mut old)?;
    let preserved = if revision(&after) == expected {
        None
    } else {
        let c = fsx::conflict_path(path);
        fsx::write_new(&c, &after, Some(path))?;
        crate::copies::note(&c, Holds::Other);
        Some(c)
    };
    Ok(Outcome::Committed {
        preserved,
        fallback: true,
    })
}

/// Create a file that must not exist yet (parent folders are created).
pub fn create(path: &Path, content: &[u8]) -> io::Result<()> {
    std::fs::create_dir_all(fsx::parent(path))?;
    let tmp = fsx::temp_for(path);
    fsx::write_new(&tmp, content, None)?;
    let r = fsx::rename_noreplace(&tmp, path);
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r?;
    fsx::fsync_dir(fsx::parent(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    #[derive(Clone, Copy, PartialEq, Eq)]
    pub(super) enum Point {
        BeforeSwap,
        DuringGrace,
    }

    type Hook = Box<dyn FnMut(&Path, &Path)>;

    thread_local! {
        static HOOK: RefCell<Option<(Point, Hook)>> = const { RefCell::new(None) };
    }

    /// Run the injected "external program" at this point, once.
    pub(super) fn hook(at: Point, path: &Path, tmp: &Path) {
        let f = HOOK.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_some_and(|(p, _)| *p == at) {
                h.take().map(|x| x.1)
            } else {
                None
            }
        });
        if let Some(mut f) = f {
            f(path, tmp);
        }
    }

    fn inject(at: Point, f: impl FnMut(&Path, &Path) + 'static) {
        HOOK.with(|h| *h.borrow_mut() = Some((at, Box::new(f))));
    }

    #[test]
    fn external_save_between_check_and_swap_is_kept() {
        // In place (Obsidian, cp) and by rename (vim, sed -i): either way the
        // external content stays at the path and ours becomes a conflict copy.
        for by_rename in [false, true] {
            let d = dir(if by_rename {
                "race-rename"
            } else {
                "race-inplace"
            });
            let p = d.join("a.md");
            std::fs::write(&p, "old\n").unwrap();
            crate::copies::take();
            inject(Point::BeforeSwap, move |path, _| {
                if by_rename {
                    let t = path.with_extension("swp");
                    std::fs::write(&t, "theirs\n").unwrap();
                    std::fs::rename(&t, path).unwrap();
                } else {
                    std::fs::write(path, "theirs\n").unwrap();
                }
            });
            let out = replace(&p, &revision(b"old\n"), b"mine\n").unwrap();
            let Outcome::Conflict {
                current,
                proposal: Some(copy),
            } = out
            else {
                panic!("{out:?}")
            };
            assert_eq!(current, Some(revision(b"theirs\n")));
            assert_eq!(std::fs::read_to_string(&p).unwrap(), "theirs\n");
            assert_eq!(std::fs::read_to_string(&copy).unwrap(), "mine\n");
            assert_eq!(entries(&d).len(), 2, "{:?}", entries(&d));
            // Noted for the call to report, as the caller's own content.
            assert_eq!(crate::copies::take(), [(copy, Holds::Yours)]);
            std::fs::remove_dir_all(&d).unwrap();
        }
    }

    #[test]
    fn late_write_to_the_replaced_file_is_preserved() {
        let d = dir("late");
        let p = d.join("a.md");
        std::fs::write(&p, "old\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        // A program that had the old file open writes to it after the swap.
        crate::copies::take();
        inject(Point::DuringGrace, |_, displaced| {
            std::fs::write(displaced, "late\n").unwrap()
        });
        let out = replace(&p, &revision(b"old\n"), b"mine\n").unwrap();
        let Outcome::Committed {
            preserved: Some(copy),
            ..
        } = out
        else {
            panic!("{out:?}")
        };
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "mine\n");
        assert_eq!(std::fs::read_to_string(&copy).unwrap(), "late\n");
        assert_eq!(crate::copies::take(), [(copy.clone(), Holds::Other)]);
        assert!(
            copy.file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("a.conflict.")
        );
        // Conflict copies are never more readable than the note.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&copy), 0o600);
            assert_eq!(mode(&p), 0o600);
        }
        assert_eq!(entries(&d).len(), 2);
        std::fs::remove_dir_all(&d).unwrap();
    }

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vaultdb-write-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn entries(d: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(d)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        v.sort();
        v
    }

    #[test]
    fn replace_commits_and_keeps_mode() {
        let d = dir("commit");
        let p = d.join("a.md");
        std::fs::write(&p, "old\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o640)).unwrap();
        }
        let out = replace(&p, &revision(b"old\n"), b"new\n").unwrap();
        assert!(
            matches!(
                out,
                Outcome::Committed {
                    preserved: None,
                    ..
                }
            ),
            "{out:?}"
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new\n");
        assert_eq!(entries(&d), ["a.md"]);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o640
            );
        }
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn stale_revision_changes_nothing() {
        let d = dir("stale");
        let p = d.join("a.md");
        std::fs::write(&p, "theirs\n").unwrap();
        let out = replace(&p, &revision(b"what I read\n"), b"mine\n").unwrap();
        assert_eq!(
            out,
            Outcome::Conflict {
                current: Some(revision(b"theirs\n")),
                proposal: None
            }
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "theirs\n");
        assert_eq!(entries(&d), ["a.md"]);
        // A deleted file is a conflict too.
        std::fs::remove_file(&p).unwrap();
        let out = replace(&p, &revision(b"theirs\n"), b"mine\n").unwrap();
        assert_eq!(
            out,
            Outcome::Conflict {
                current: None,
                proposal: None
            }
        );
        assert!(entries(&d).is_empty());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn fallback_checked_rename() {
        let d = dir("fallback");
        let p = d.join("a.md");
        std::fs::write(&p, "old\n").unwrap();
        let tmp = fsx::temp_for(&p);
        fsx::write_new(&tmp, b"new\n", Some(&p)).unwrap();
        let out = checked_rename(&p, &tmp, &revision(b"old\n")).unwrap();
        assert_eq!(
            out,
            Outcome::Committed {
                preserved: None,
                fallback: true
            }
        );
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "new\n");
        assert_eq!(entries(&d), ["a.md"]);
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn create_never_replaces() {
        let d = dir("create");
        let p = d.join("sub/new.md");
        create(&p, b"one\n").unwrap();
        let e = create(&p, b"two\n").unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(std::fs::read_to_string(&p).unwrap(), "one\n");
        assert_eq!(entries(&d.join("sub")), ["new.md"]);
        std::fs::remove_dir_all(&d).unwrap();
    }
}
