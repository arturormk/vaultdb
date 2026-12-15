//! Several changes to notes as one transaction (§20): property edits, body
//! edits, new notes, whole-note replacements and deletes, applied all
//! together or not at all.
//!
//! Every step is worked out in memory under the vault lock, in order: a step
//! sees the note as the earlier steps left it. Then the final content of
//! each file is committed with one journaled transaction (D19), which checks
//! every file's revision again as it writes. If any step cannot be made, or
//! another program changed one of the files, nothing is changed.

use vaultdb_write::txn::Op as TxnOp;

use crate::{BodyEdit, BodyReport, Error, Op, Result, Vault, attach, io_err};

/// Most steps in one batch.
pub const MAX_STEPS: usize = 1000;

/// One change in a batch.
#[derive(Debug, Clone)]
pub enum Step {
    /// Set and remove frontmatter properties.
    Properties {
        path: String,
        expected: Option<String>,
        ops: Vec<Op>,
    },
    /// Edit the body; see [`crate::Vault::edit_body`].
    Body {
        path: String,
        expected: Option<String>,
        edits: Vec<BodyEdit>,
    },
    /// A new note, which must not exist.
    Create { path: String, content: String },
    /// The whole note.
    Replace {
        path: String,
        expected: Option<String>,
        content: String,
    },
    /// Into the vault's trash, or for good. Files only, not folders.
    Delete {
        path: String,
        expected: Option<String>,
        permanent: bool,
    },
}

impl Step {
    pub fn path(&self) -> &str {
        match self {
            Step::Properties { path, .. }
            | Step::Body { path, .. }
            | Step::Create { path, .. }
            | Step::Replace { path, .. }
            | Step::Delete { path, .. } => path,
        }
    }

    fn expected(&self) -> Option<&str> {
        match self {
            Step::Properties { expected, .. }
            | Step::Body { expected, .. }
            | Step::Replace { expected, .. }
            | Step::Delete { expected, .. } => expected.as_deref(),
            Step::Create { .. } => None,
        }
    }
}

/// What one step did.
#[derive(Debug, Clone, PartialEq)]
pub struct StepDone {
    pub path: String,
    /// False when the step left the note as it was.
    pub changed: bool,
    /// For body edits: where each edit landed in the note as this step left it.
    pub body: Option<BodyReport>,
}

/// A file the batch touched, as it is now.
#[derive(Debug, Clone, PartialEq)]
pub struct FileDone {
    pub path: String,
    /// Its revision now (`None`: deleted).
    pub revision: Option<String>,
    /// Its revision before (`None`: created).
    pub previous: Option<String>,
    /// Where a deleted file went (`None`: deleted for good, or not deleted).
    pub trash: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Batched {
    pub steps: Vec<StepDone>,
    /// Every file the batch touched, in the order first touched.
    pub files: Vec<FileDone>,
    /// False when no step changed anything (nothing was written).
    pub changed: bool,
    /// Late writes by other programs, kept as conflict copies.
    pub preserved: Vec<String>,
    pub index_warning: Option<String>,
}

#[derive(Debug, Clone)]
enum Now {
    Missing,
    Text(String),
    /// Not text: only a delete applies.
    Binary,
    Deleted {
        permanent: bool,
    },
}

#[derive(Debug)]
struct File {
    path: String,
    /// Revision on disk when first read (`None`: no file).
    original: Option<String>,
    original_text: Option<String>,
    now: Now,
    /// Index of the first step that touched it.
    first_step: usize,
}

impl Vault {
    /// Apply `steps` as one transaction: every step, or none.
    pub fn batch(&mut self, steps: &[Step]) -> Result<Batched> {
        if steps.is_empty() {
            return Err(Error::Refused(
                "nothing to do: give at least one step".into(),
            ));
        }
        if steps.len() > MAX_STEPS {
            return Err(Error::Refused(format!(
                "{} steps: a batch takes at most {MAX_STEPS}; split it",
                steps.len()
            )));
        }
        let at = |i: usize, e: Error| Error::Step {
            index: i,
            path: steps[i].path().to_string(),
            source: Box::new(e),
        };
        // Paths first: nothing is read or locked for a request that names a
        // path it may not touch.
        for (i, s) in steps.iter().enumerate() {
            let notes_only = !matches!(s, Step::Delete { .. });
            self.resolve(s.path(), notes_only).map_err(|e| at(i, e))?;
        }
        let lock = self.lock()?;
        let mut files: Vec<File> = Vec::new();
        let mut done = Vec::with_capacity(steps.len());
        for (i, s) in steps.iter().enumerate() {
            let d = self.step(&mut files, i, s).map_err(|e| at(i, e))?;
            done.push(d);
        }

        let mut ops = Vec::new();
        let mut out = Vec::with_capacity(files.len());
        for f in &files {
            let mut fd = FileDone {
                path: f.path.clone(),
                revision: f.original.clone(),
                previous: f.original.clone(),
                trash: None,
            };
            match (&f.original, &f.now) {
                (Some(rev), Now::Deleted { permanent }) => {
                    fd.revision = None;
                    if *permanent {
                        ops.push(TxnOp::Delete {
                            path: f.path.clone(),
                            expected: rev.clone(),
                        });
                    } else {
                        let to = self
                            .trash_path(&f.path, false)
                            .map_err(|e| at(f.first_step, e))?;
                        fd.trash = Some(to.clone());
                        ops.push(TxnOp::Move {
                            from: f.path.clone(),
                            to,
                            expected: rev.clone(),
                        });
                    }
                }
                (Some(rev), Now::Text(t)) if f.original_text.as_deref() != Some(t) => {
                    fd.revision = Some(vaultdb_core::revision(t.as_bytes()));
                    ops.push(TxnOp::Write {
                        path: f.path.clone(),
                        expected: rev.clone(),
                        content: t.clone().into_bytes().into(),
                    });
                }
                (None, Now::Text(t)) => {
                    fd.revision = Some(vaultdb_core::revision(t.as_bytes()));
                    ops.push(TxnOp::Create {
                        path: f.path.clone(),
                        content: t.clone().into_bytes().into(),
                    });
                }
                _ => {}
            }
            out.push(fd);
        }
        if ops.is_empty() {
            return Ok(Batched {
                steps: done,
                files: out,
                changed: false,
                preserved: Vec::new(),
                index_warning: None,
            });
        }
        let preserved = self.commit(&lock, &ops).map_err(|e| {
            // Name the step that first touched the file it is about.
            let p = match &e {
                Error::Conflict { path, .. } | Error::AlreadyExists(path) => Some(path.clone()),
                _ => None,
            };
            match p.and_then(|p| files.iter().find(|f| f.path == p)) {
                Some(f) => at(f.first_step, e),
                None => e,
            }
        })?;
        drop(lock);
        let index_warning = self.index.sync(false).err().map(|e| e.to_string());
        Ok(Batched {
            steps: done,
            files: out,
            changed: true,
            preserved,
            index_warning,
        })
    }

    fn step(&self, files: &mut Vec<File>, i: usize, s: &Step) -> Result<StepDone> {
        let rel = s.path();
        let k = match files.iter().position(|f| f.path == rel) {
            Some(k) => {
                let f = &files[k];
                if let Some(exp) = s.expected() {
                    match &f.original {
                        None => {
                            return Err(Error::Refused(format!(
                                "{rel:?} is created by an earlier step of this batch: \
                                 leave expected_revision out"
                            )));
                        }
                        // Every step names the revision the caller read,
                        // not one in between.
                        Some(orig) if orig != exp => {
                            return Err(Error::Conflict {
                                path: rel.into(),
                                expected: exp.into(),
                                current: Some(orig.clone()),
                                proposal: None,
                            });
                        }
                        Some(_) => {}
                    }
                }
                k
            }
            None => {
                let f = self.load(rel, i)?;
                match (&f.original, s.expected()) {
                    (Some(cur), Some(exp)) if cur != exp => {
                        return Err(Error::Conflict {
                            path: rel.into(),
                            expected: exp.into(),
                            current: Some(cur.clone()),
                            proposal: None,
                        });
                    }
                    (None, Some(_)) => return Err(Error::NotFound(rel.into())),
                    (Some(_), None)
                        if matches!(
                            s,
                            Step::Properties { .. } | Step::Body { .. } | Step::Replace { .. }
                        ) =>
                    {
                        return Err(Error::Refused(format!(
                            "{rel:?} needs expected_revision (from read_note) on the first \
                             step that changes it"
                        )));
                    }
                    _ => {}
                }
                files.push(f);
                files.len() - 1
            }
        };
        let f = &mut files[k];
        let text = || -> Result<&String> {
            match &f.now {
                Now::Text(t) => Ok(t),
                Now::Missing => Err(Error::NotFound(rel.into())),
                Now::Binary => Err(Error::NotText(rel.into())),
                Now::Deleted { .. } => Err(Error::Refused(format!(
                    "{rel:?} is deleted by an earlier step of this batch"
                ))),
            }
        };
        let edit = |reason: String| Error::Edit {
            path: rel.into(),
            reason,
        };
        let (new, body) = match s {
            Step::Properties { ops, .. } => {
                if ops.is_empty() {
                    return Err(Error::Refused(
                        "nothing to do: give `set` and/or `remove`".into(),
                    ));
                }
                let t = text()?;
                (
                    Now::Text(vaultdb_write::edit_all(t, ops).map_err(|e| edit(e.to_string()))?),
                    None,
                )
            }
            Step::Body { edits, .. } => {
                if edits.is_empty() {
                    return Err(Error::Refused(
                        "nothing to do: give at least one edit".into(),
                    ));
                }
                let a =
                    vaultdb_core::body::apply(text()?, edits).map_err(|e| edit(e.to_string()))?;
                let report = BodyReport {
                    ranges: a.ranges,
                    hints: a.hints,
                };
                (Now::Text(a.content), Some(report))
            }
            Step::Replace { content, .. } => {
                text()?;
                (Now::Text(content.clone()), None)
            }
            Step::Create { content, .. } => {
                match (&f.original, &f.now) {
                    (None, Now::Missing) => {}
                    (Some(_), Now::Deleted { .. }) => {
                        return Err(Error::Refused(format!(
                            "{rel:?} is deleted by an earlier step of this batch; a batch \
                             cannot create a note where it deletes one (replace it instead)"
                        )));
                    }
                    _ => return Err(Error::AlreadyExists(rel.into())),
                }
                (Now::Text(content.clone()), None)
            }
            Step::Delete { permanent, .. } => {
                match (&f.original, &f.now) {
                    (None, Now::Text(_)) => {
                        return Err(Error::Refused(format!(
                            "{rel:?} is created by an earlier step of this batch; leave both out"
                        )));
                    }
                    (None, _) => return Err(Error::NotFound(rel.into())),
                    (_, Now::Deleted { .. }) => {
                        return Err(Error::Refused(format!(
                            "{rel:?} is deleted by an earlier step of this batch"
                        )));
                    }
                    _ => {}
                }
                (
                    Now::Deleted {
                        permanent: *permanent,
                    },
                    None,
                )
            }
        };
        let changed = match (&f.now, &new) {
            (Now::Text(a), Now::Text(b)) => a != b,
            _ => true,
        };
        f.now = new;
        Ok(StepDone {
            path: rel.to_string(),
            changed,
            body,
        })
    }

    /// A file as it is on disk, read under the lock.
    fn load(&self, rel: &str, step: usize) -> Result<File> {
        let full = self.root.join(rel);
        if std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_dir()) {
            return Err(Error::Refused(format!(
                "{rel:?} is a folder: a batch changes files; move or delete folders with \
                 move_note and delete_note"
            )));
        }
        let note = rel
            .rsplit_once('.')
            .is_some_and(|(_, e)| e.eq_ignore_ascii_case("md"));
        if !note {
            // Only deleted (other steps take notes only): hash it as a
            // stream, never holding a large file in memory.
            let rev = vaultdb_write::fsx::file_rev(&full).map_err(io_err(rel))?;
            return Ok(File {
                path: rel.to_string(),
                now: if rev.is_some() {
                    Now::Binary
                } else {
                    Now::Missing
                },
                original: rev,
                original_text: None,
                first_step: step,
            });
        }
        let read = vaultdb_write::fsx::read_rev(&full).map_err(io_err(rel))?;
        Ok(match read {
            None => File {
                path: rel.to_string(),
                original: None,
                original_text: None,
                now: Now::Missing,
                first_step: step,
            },
            Some((bytes, rev)) => {
                let text = (!attach::known_binary(rel, &bytes))
                    .then(|| String::from_utf8(bytes).ok())
                    .flatten();
                File {
                    path: rel.to_string(),
                    original: Some(rev),
                    now: text.clone().map_or(Now::Binary, Now::Text),
                    original_text: text,
                    first_step: step,
                }
            }
        })
    }
}
