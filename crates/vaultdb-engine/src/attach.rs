//! Attachments: binary files (images, PDFs, ...) the caller places at an
//! exact path (D21). They are created without ever replacing a file,
//! optionally embedded in a note in the same transaction, and replaced only
//! at a known revision, the old version going to the trash.

use serde_json::Value as Json;
use vaultdb_core::Resolver;
use vaultdb_core::body::{BodyEdit, Target};
use vaultdb_write::txn::{Content, Op as TxnOp};

use crate::{Error, Result, Vault, io_err};

/// The largest attachment VaultDB writes, in bytes.
pub const MAX_ATTACHMENT: usize = 16 << 20;

/// The largest upload (a file sent whole, streamed to disk), in bytes.
pub const MAX_UPLOAD: u64 = 4 << 30;

/// Uploads not finished after this long are deleted.
const STALE_UPLOAD: std::time::Duration = std::time::Duration::from_secs(24 * 3600);

/// A file the caller wrote into [`Vault::uploads_dir`], made durable and
/// hashed by [`Staged::seal`], ready to commit with [`Vault::attach_staged`]
/// or [`Vault::replace_staged`]. Committing consumes it; otherwise the caller
/// deletes it.
#[derive(Debug, Clone)]
pub struct Staged(vaultdb_write::fsx::Sealed);

impl Staged {
    /// Fsync and hash `file`. It reads the whole file, so call it before
    /// handing the upload to the vault (off the thread that serves the
    /// vault): the commit then holds the vault write lock only to check the
    /// file is unchanged and rename it, whatever its size.
    pub fn seal(file: &std::path::Path) -> std::io::Result<Staged> {
        vaultdb_write::fsx::seal(file).map(Staged)
    }

    pub fn file(&self) -> &std::path::Path {
        &self.0.file
    }

    pub fn revision(&self) -> &str {
        &self.0.revision
    }

    pub fn size(&self) -> u64 {
        self.0.size()
    }
}

/// The first bytes of a file: enough for every type check.
fn head(path: &std::path::Path) -> std::io::Result<Vec<u8>> {
    use std::io::Read;
    let mut b = Vec::new();
    std::fs::File::open(path)?
        .take(64 << 10)
        .read_to_end(&mut b)?;
    Ok(b)
}

/// Where to embed a new attachment.
#[derive(Debug, Clone, PartialEq)]
pub struct Embed {
    /// The note that gets `![[…]]`.
    pub note: String,
    /// The note's revision (required: the note is changed).
    pub expected: String,
    /// Append under this heading; the end of the note if `None`.
    pub heading: Option<String>,
}

/// What [`Vault::attach`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Attached {
    pub path: String,
    pub revision: String,
    pub size: u64,
    /// MIME type read from the bytes, if known.
    pub mime: Option<String>,
    /// The note that now embeds it: path, new revision, the line written.
    pub embedded: Option<(String, String, usize)>,
    /// Late writes by other programs to files this replaced, kept as
    /// conflict copies (vault-relative).
    pub preserved: Vec<String>,
    pub index_warning: Option<String>,
}

/// What [`Vault::replace_file`] did.
#[derive(Debug, Clone, PartialEq)]
pub struct Replaced {
    pub path: String,
    pub revision: String,
    pub previous: String,
    pub size: u64,
    pub mime: Option<String>,
    /// Where the replaced version was kept.
    pub previous_kept: String,
    /// Notes that link to or embed the file: they now show the new version.
    pub linked_from: Vec<String>,
    /// Late writes by other programs to files this replaced, kept as
    /// conflict copies (vault-relative).
    pub preserved: Vec<String>,
    pub index_warning: Option<String>,
}

/// A file's details without its content (for files that are not text).
#[derive(Debug, Clone, PartialEq)]
pub struct FileInfo {
    pub path: String,
    pub revision: String,
    pub size: u64,
    pub mime: Option<String>,
    /// Width and height, for images.
    pub dimensions: Option<(usize, usize)>,
    pub linked_from: Vec<String>,
}

fn ext_of(p: &str) -> String {
    let name = p.rsplit('/').next().unwrap_or(p);
    name.rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default()
}

/// Spellings of the same extension.
fn canonical(ext: &str) -> &str {
    match ext {
        "jpeg" | "jpe" => "jpg",
        "tiff" => "tif",
        "htm" => "html",
        "mpeg" => "mpg",
        e => e,
    }
}

/// Check that the bytes are what the extension says, as far as their
/// content can tell. Returns the MIME type found.
pub fn check_type(path: &str, bytes: &[u8]) -> std::result::Result<Option<String>, String> {
    let ext = ext_of(path);
    if ext.is_empty() {
        return Err(format!(
            "{path:?} has no extension: give the file name with its type, like \"photo.png\""
        ));
    }
    let found = infer::get(bytes);
    match found {
        Some(t) if t.matcher_type() == infer::MatcherType::Text => {
            Ok(Some(t.mime_type().to_string()))
        }
        Some(t) => {
            if canonical(t.extension()) == canonical(&ext) {
                Ok(Some(t.mime_type().to_string()))
            } else {
                Err(format!(
                    "the content is a {} file ({}), but {path:?} says .{ext}: name it .{} \
                     or check that this is the right file",
                    t.extension().to_uppercase(),
                    t.mime_type(),
                    t.extension()
                ))
            }
        }
        None if infer::is_supported(canonical(&ext)) => Err(format!(
            "the content is not a .{ext} file (its first bytes do not match): check that \
             this is the right file and that it was encoded completely"
        )),
        None => Ok(None),
    }
}

/// Whether a file is binary content even if its bytes happen to be UTF-8:
/// the content says so (a PDF, an image, ...). Notes are always text.
pub(crate) fn known_binary(rel: &str, bytes: &[u8]) -> bool {
    ext_of(rel) != "md"
        && infer::get(bytes).is_some_and(|t| t.matcher_type() != infer::MatcherType::Text)
}

impl Vault {
    fn attachment_path(&self, rel: &str) -> Result<std::path::PathBuf> {
        let full = self.resolve(rel, false)?;
        if ext_of(rel) == "md" {
            return Err(Error::Refused(format!(
                "{rel:?} is a note: use create_note (or replace_note) for Markdown"
            )));
        }
        Ok(full)
    }

    fn check_bytes(&self, rel: &str, bytes: &[u8]) -> Result<Option<String>> {
        if bytes.len() > MAX_ATTACHMENT {
            return Err(Error::Refused(format!(
                "{rel:?}: {} bytes is over the limit of {} MB",
                bytes.len(),
                MAX_ATTACHMENT >> 20
            )));
        }
        if bytes.is_empty() {
            return Err(Error::Refused(format!("{rel:?}: the file is empty")));
        }
        check_type(rel, bytes).map_err(Error::Refused)
    }

    /// Notes (other than `rel`) with a link that reaches `rel`.
    fn linked_from(&self, rel: &str) -> Vec<String> {
        let mut out: Vec<String> = self
            .index
            .query(
                "SELECT DISTINCT path, resolved FROM links WHERE status = 'resolved'",
                usize::MAX,
            )
            .map(|r| r.rows)
            .unwrap_or_default()
            .iter()
            .filter(|r| r[1].as_str() == Some(rel))
            .filter_map(|r| r[0].as_str().filter(|p| *p != rel).map(String::from))
            .collect();
        out.sort();
        out.dedup();
        out
    }

    /// Create a binary file at exactly `rel` (never replacing anything), and
    /// optionally embed it in a note, in one transaction.
    pub fn attach(&mut self, rel: &str, bytes: &[u8], embed: Option<&Embed>) -> Result<Attached> {
        let full = self.attachment_path(rel)?;
        let mime = self.check_bytes(rel, bytes)?;
        let note_full = match embed {
            Some(e) => Some(self.resolve(&e.note, true)?),
            None => None,
        };
        let lock = self.lock()?;
        if std::fs::symlink_metadata(&full).is_ok() {
            return Err(Error::AlreadyExists(rel.to_string()));
        }
        let mut ops = vec![TxnOp::Create {
            path: rel.to_string(),
            content: bytes.to_vec().into(),
        }];
        let mut embedded = None;
        if let (Some(e), Some(note_full)) = (embed, note_full) {
            let (nb, current) = vaultdb_write::fsx::read_rev(&note_full)
                .map_err(io_err(&e.note))?
                .ok_or_else(|| Error::NotFound(e.note.clone()))?;
            if current != e.expected {
                return Err(Error::Conflict {
                    path: e.note.clone(),
                    expected: e.expected.clone(),
                    current: Some(current),
                    proposal: None,
                });
            }
            let text = String::from_utf8(nb).map_err(|_| Error::NotText(e.note.clone()))?;
            // The embed names the file as briefly as reaches it alone, with
            // the new file counted.
            self.index.sync(false)?;
            let mut paths: Vec<String> = self
                .index
                .query("SELECT path FROM files", usize::MAX)?
                .rows
                .iter()
                .filter_map(|r| r.first().and_then(Json::as_str).map(String::from))
                .collect();
            paths.push(rel.to_string());
            let resolver = Resolver::new(paths.iter().map(String::as_str));
            let target = vaultdb_core::relink::shortest_target(rel, &e.note, &resolver);
            let edit = BodyEdit::Append {
                target: e.heading.clone().map(|h| Target {
                    heading: Some(h),
                    line: None,
                }),
                text: format!("![[{target}]]"),
            };
            let applied = vaultdb_core::body::apply(&text, &[edit]).map_err(|err| Error::Edit {
                path: e.note.clone(),
                reason: err.to_string(),
            })?;
            let new_rev = vaultdb_core::revision(applied.content.as_bytes());
            embedded = Some((e.note.clone(), new_rev, applied.ranges[0].line_start));
            ops.push(TxnOp::Write {
                path: e.note.clone(),
                expected: current,
                content: applied.content.into_bytes().into(),
            });
        }
        let preserved = self.commit(&lock, &ops)?;
        drop(lock);
        let index_warning = self.sync_ops(&ops, &preserved);
        Ok(Attached {
            path: rel.to_string(),
            revision: vaultdb_core::revision(bytes),
            size: bytes.len() as u64,
            mime,
            embedded,
            preserved,
            index_warning,
        })
    }

    /// Replace a binary file at revision `expected` with new bytes of the
    /// same type. The old version is kept in `.trash/`, in the same
    /// transaction.
    pub fn replace_file(&mut self, rel: &str, bytes: &[u8], expected: &str) -> Result<Replaced> {
        let full = self.attachment_path(rel)?;
        let mime = self.check_bytes(rel, bytes)?;
        let lock = self.lock()?;
        let (old, current) = vaultdb_write::fsx::read_rev(&full)
            .map_err(io_err(rel))?
            .ok_or_else(|| Error::NotFound(rel.to_string()))?;
        if current != expected {
            return Err(Error::Conflict {
                path: rel.into(),
                expected: expected.into(),
                current: Some(current),
                proposal: None,
            });
        }
        let new_rev = vaultdb_core::revision(bytes);
        if new_rev == current {
            return Err(Error::Refused(format!(
                "{rel:?} already has exactly this content; nothing to replace"
            )));
        }
        let kept = self.trash_path(rel, false)?;
        let ops = [
            TxnOp::Create {
                path: kept.clone(),
                content: old.into(),
            },
            TxnOp::Write {
                path: rel.to_string(),
                expected: current.clone(),
                content: bytes.to_vec().into(),
            },
        ];
        let preserved = self.commit(&lock, &ops)?;
        drop(lock);
        let index_warning = self.sync_ops(&ops, &preserved);
        Ok(Replaced {
            path: rel.to_string(),
            revision: new_rev,
            previous: current,
            size: bytes.len() as u64,
            mime,
            previous_kept: kept,
            linked_from: self.linked_from(rel),
            preserved,
            index_warning,
        })
    }

    /// Where uploads are written before they are committed: in VaultDB's
    /// operational folder, on the vault's filesystem, so a commit renames
    /// rather than copies. Created when missing.
    pub fn uploads_dir(&self) -> Result<std::path::PathBuf> {
        let d = self.root.join(vaultdb_core::OPS_DIR).join("uploads");
        std::fs::create_dir_all(&d).map_err(io_err(".vaultdb/uploads"))?;
        Ok(d)
    }

    /// Check, before receiving any content, that `rel` is a path an upload
    /// may be written to.
    pub fn check_upload_path(&self, rel: &str) -> Result<()> {
        self.attachment_path(rel).map(|_| ())
    }

    /// Delete uploads nobody has added to for a day (a client that went
    /// away), with everything kept about them: the files of one upload share
    /// a name before the extension, and the newest of them counts.
    pub fn prune_uploads(&self) -> usize {
        let dir = self.root.join(vaultdb_core::OPS_DIR).join("uploads");
        let Ok(entries) = std::fs::read_dir(dir) else {
            return 0;
        };
        let mut groups: std::collections::HashMap<String, (std::time::SystemTime, Vec<_>)> =
            std::collections::HashMap::new();
        for e in entries.flatten() {
            let Ok(modified) = e.metadata().and_then(|m| m.modified()) else {
                continue;
            };
            let name = e.file_name().to_string_lossy().into_owned();
            let id = name.split('.').next().unwrap_or_default().to_string();
            let g = groups
                .entry(id)
                .or_insert((std::time::SystemTime::UNIX_EPOCH, Vec::new()));
            g.0 = g.0.max(modified);
            g.1.push(e.path());
        }
        groups
            .into_values()
            .filter(|(newest, _)| newest.elapsed().is_ok_and(|age| age > STALE_UPLOAD))
            .flat_map(|(_, files)| files)
            .filter(|f| std::fs::remove_file(f).is_ok())
            .count()
    }

    /// How long an upload nobody adds to is kept.
    pub fn upload_lifetime(&self) -> std::time::Duration {
        STALE_UPLOAD
    }

    /// Before an upload starts: could it be committed now? `rel` must be a
    /// path for a file (not a note), free when `expected` is `None`, else at
    /// revision `expected`. Checked again at the commit, which is what
    /// counts; this spares a client sending gigabytes that cannot land.
    pub fn check_upload(&self, rel: &str, expected: Option<&str>) -> Result<()> {
        let full = self.attachment_path(rel)?;
        match expected {
            None if std::fs::symlink_metadata(&full).is_ok() => {
                Err(Error::AlreadyExists(rel.to_string()))
            }
            None => Ok(()),
            Some(exp) => {
                let current = vaultdb_write::fsx::file_rev(&full)
                    .map_err(io_err(rel))?
                    .ok_or_else(|| Error::NotFound(rel.to_string()))?;
                if current == exp {
                    Ok(())
                } else {
                    Err(Error::Conflict {
                        path: rel.into(),
                        expected: exp.into(),
                        current: Some(current),
                        proposal: None,
                    })
                }
            }
        }
    }

    fn check_staged(&self, rel: &str, staged: &Staged) -> Result<Option<String>> {
        if staged.size() == 0 {
            return Err(Error::Refused(format!("{rel:?}: the file is empty")));
        }
        if staged.size() > MAX_UPLOAD {
            return Err(Error::Refused(format!(
                "{rel:?}: {} bytes is over the limit of {} GB",
                staged.size(),
                MAX_UPLOAD >> 30
            )));
        }
        let head = head(staged.file()).map_err(io_err(rel))?;
        check_type(rel, &head).map_err(Error::Refused)
    }

    /// [`Vault::attach`] for an upload staged on disk (any size up to
    /// [`MAX_UPLOAD`]): create `rel`, never replacing anything.
    pub fn attach_staged(&mut self, rel: &str, staged: &Staged) -> Result<Attached> {
        let full = self.attachment_path(rel)?;
        let mime = self.check_staged(rel, staged)?;
        let lock = self.lock()?;
        if std::fs::symlink_metadata(&full).is_ok() {
            return Err(Error::AlreadyExists(rel.to_string()));
        }
        let ops = [TxnOp::Create {
            path: rel.to_string(),
            content: Content::Staged(staged.0.clone()),
        }];
        let preserved = self.commit(&lock, &ops)?;
        // Known: the index need not read the file again (it may be GBs).
        let _ = self.index.know_revision(rel, staged.revision());
        drop(lock);
        let index_warning = self.sync_ops(&ops, &preserved);
        Ok(Attached {
            path: rel.to_string(),
            revision: staged.revision().to_string(),
            size: staged.size(),
            mime,
            embedded: None,
            preserved,
            index_warning,
        })
    }

    /// [`Vault::replace_file`] for an upload staged on disk: replace `rel`,
    /// which must be at revision `expected`, keeping the old version in
    /// `.trash/`. Neither version passes through memory.
    pub fn replace_staged(
        &mut self,
        rel: &str,
        staged: &Staged,
        expected: &str,
    ) -> Result<Replaced> {
        let full = self.attachment_path(rel)?;
        let mime = self.check_staged(rel, staged)?;
        let lock = self.lock()?;
        let current = vaultdb_write::fsx::file_rev(&full)
            .map_err(io_err(rel))?
            .ok_or_else(|| Error::NotFound(rel.to_string()))?;
        let conflict = |current: String| Error::Conflict {
            path: rel.into(),
            expected: expected.into(),
            current: Some(current),
            proposal: None,
        };
        if current != expected {
            return Err(conflict(current));
        }
        if staged.revision() == current {
            return Err(Error::Refused(format!(
                "{rel:?} already has exactly this content; nothing to replace"
            )));
        }
        // The old version goes to the trash as a copy made now (a reflink
        // where the filesystem has them), sealed and checked against the
        // revision. Replacing still reads the old version twice under the
        // lock (its revision, its copy); the new one is not read again.
        let old = staged.file().with_extension("old");
        let _ = std::fs::remove_file(&old);
        let copied = std::fs::copy(&full, &old)
            .and_then(|_| vaultdb_write::fsx::seal(&old))
            .map_err(io_err(rel));
        let old_sealed = match copied {
            Ok(s) if s.revision == current => s,
            Ok(s) => {
                let _ = std::fs::remove_file(&old);
                return Err(conflict(s.revision));
            }
            Err(e) => {
                let _ = std::fs::remove_file(&old);
                return Err(e);
            }
        };
        let kept = self.trash_path(rel, false)?;
        let ops = [
            TxnOp::Create {
                path: kept.clone(),
                content: Content::Staged(old_sealed),
            },
            TxnOp::Write {
                path: rel.to_string(),
                expected: current.clone(),
                content: Content::Staged(staged.0.clone()),
            },
        ];
        let done = self.commit(&lock, &ops);
        let _ = std::fs::remove_file(&old);
        let preserved = done?;
        let _ = self.index.know_revision(rel, staged.revision());
        let _ = self.index.know_revision(&kept, &current);
        drop(lock);
        let index_warning = self.sync_ops(&ops, &preserved);
        Ok(Replaced {
            path: rel.to_string(),
            revision: staged.revision().to_string(),
            previous: current,
            size: staged.size(),
            mime,
            previous_kept: kept,
            linked_from: self.linked_from(rel),
            preserved,
            index_warning,
        })
    }

    /// A file's details, read from disk (for any file; used for files that
    /// are not text).
    pub fn file_info(&self, rel: &str) -> Result<FileInfo> {
        let full = self.resolve(rel, false)?;
        let (bytes, revision) = vaultdb_write::fsx::read_rev(&full)
            .map_err(io_err(rel))?
            .ok_or_else(|| Error::NotFound(rel.to_string()))?;
        let mime = infer::get(&bytes).map(|t| t.mime_type().to_string());
        let dimensions = imagesize::blob_size(&bytes)
            .ok()
            .map(|s| (s.width, s.height));
        Ok(FileInfo {
            path: rel.to_string(),
            revision,
            size: bytes.len() as u64,
            mime,
            dimensions,
            linked_from: self.linked_from(rel),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::check_type;

    const PNG: &[u8] =
        b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";

    #[test]
    fn types_are_checked_against_the_bytes() {
        assert_eq!(
            check_type("a.png", PNG).unwrap().as_deref(),
            Some("image/png")
        );
        assert!(check_type("a.PNG", PNG).is_ok());
        let e = check_type("a.pdf", PNG).unwrap_err();
        assert!(e.contains("PNG") && e.contains("name it .png"), "{e}");
        let e = check_type("a.pdf", b"not a pdf at all").unwrap_err();
        assert!(e.contains("not a .pdf file"), "{e}");
        assert!(check_type("a.jpeg", b"\xff\xd8\xff\xe0\0\x10JFIF\0").is_ok());
        // Formats the bytes cannot tell apart are let through.
        assert!(check_type("data.csv", b"a,b\n1,2\n").is_ok());
        assert!(check_type("d.svg", b"<svg xmlns=\"http://www.w3.org/2000/svg\"/>").is_ok());
        assert!(check_type("noext", PNG).is_err());
    }
}
