//! Moving, renaming and deleting files (§14, §20): one transaction that
//! moves the file and updates every link to it (D18, D19).

use std::collections::HashMap;

use serde_json::Value as Json;
use vaultdb_core::Resolver;
use vaultdb_core::relink::{Change, relink};
use vaultdb_index::Intent;
use vaultdb_write::txn::{self, Op as TxnOp, Outcome as TxnOutcome};

use crate::{Error, GrepOptions, Result, Vault, io_err};

/// Where deleted files go unless the delete is permanent (Obsidian's own
/// vault trash folder).
pub const TRASH: &str = ".trash";

/// Most mentions of the old name reported after a move.
const MENTIONS: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub struct MoveOptions {
    /// Rewrite links to the file (and the file's own relative links).
    pub update_links: bool,
    /// Move even if some links cannot be rewritten exactly (they then break).
    pub allow_unfixed_links: bool,
}

impl Default for MoveOptions {
    fn default() -> Self {
        MoveOptions {
            update_links: true,
            allow_unfixed_links: false,
        }
    }
}

/// The links rewritten in one note.
#[derive(Debug, Clone, PartialEq)]
pub struct NoteLinks {
    /// The note's path after the move.
    pub path: String,
    pub revision: String,
    pub changes: Vec<Change>,
}

/// A place that names the old file in a way no parser reads as a link
/// (plain text, HTML, plugin queries): not changed, only reported.
#[derive(Debug, Clone, PartialEq)]
pub struct Mention {
    pub path: String,
    pub line: usize,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Moved {
    pub from: String,
    pub to: String,
    /// The moved file's revision at its new path (`None` for a folder).
    pub revision: Option<String>,
    /// How many files of the vault moved (1 for a file).
    pub files: usize,
    /// Notes whose links were rewritten (the moved note itself included).
    pub updated: Vec<NoteLinks>,
    /// Links that could not be rewritten and now point nowhere (only with
    /// `allow_unfixed_links`): "path line N: text (reason)".
    pub unfixed: Vec<String>,
    /// Other mentions of the old name, for the caller to review.
    pub mentions: Vec<Mention>,
    /// Late writes by other programs to files this replaced, kept as
    /// conflict copies (vault-relative).
    pub preserved: Vec<String>,
    pub index_warning: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Deleted {
    pub path: String,
    /// Where the file went; `None` when deleted permanently.
    pub trash: Option<String>,
    /// Notes that still link to it (those links are now unresolved).
    pub linked_from: Vec<String>,
    /// Late writes by other programs to files this replaced, kept as
    /// conflict copies (vault-relative).
    pub preserved: Vec<String>,
    pub index_warning: Option<String>,
}

fn ext_of(p: &str) -> String {
    let name = p.rsplit('/').next().unwrap_or(p);
    name.rsplit_once('.')
        .map(|(_, e)| e.to_lowercase())
        .unwrap_or_default()
}

fn stem_of(p: &str) -> &str {
    let name = p.rsplit('/').next().unwrap_or(p);
    match name.rsplit_once('.') {
        Some((s, e)) if e.eq_ignore_ascii_case("md") => s,
        _ => name,
    }
}

fn is_md(p: &str) -> bool {
    ext_of(p) == "md"
}

impl Vault {
    fn column(&self, sql: &str) -> Result<Vec<Vec<Json>>> {
        Ok(self.index.query(sql, usize::MAX)?.rows)
    }

    /// Check a folder path given for a move or delete: an existing folder
    /// that is part of the vault, not the vault itself.
    fn folder_ok(&self, rel: &str) -> Result<()> {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if !self.index.scan_options().includes_dir(name) {
            return Err(Error::Protected(rel.to_string()));
        }
        Ok(())
    }

    /// Move or rename a file (a note or an attachment) or a folder with
    /// everything in it, and update the links to what moved, all in one
    /// transaction. `to` may name an existing folder or end in `/`: what
    /// moves keeps its name there.
    pub fn move_path(
        &mut self,
        from: &str,
        to: &str,
        expected: Option<&str>,
        opts: &MoveOptions,
    ) -> Result<Moved> {
        let from = from.trim_end_matches('/');
        let from_full = self.resolve(from, false)?;
        let is_dir = std::fs::symlink_metadata(&from_full).is_ok_and(|m| m.is_dir());
        let name = from.rsplit('/').next().unwrap_or(from);
        // A file given a folder goes into it. A folder's `to` is always its
        // new path: "into" would be a guess, and agents write `Archive/X/`
        // meaning the folder X itself.
        let to = if is_dir {
            to.trim_end_matches('/').to_string()
        } else if to.ends_with('/') || self.root.join(to).is_dir() {
            format!("{}/{name}", to.trim_end_matches('/'))
        } else {
            to.to_string()
        };
        let to = to.trim_start_matches('/').to_string();
        let to_full = self.resolve(&to, false)?;
        if from == to {
            return Err(Error::Refused(format!("{from:?} is already at {to:?}")));
        }
        if is_dir {
            self.folder_ok(from)?;
            self.folder_ok(&to)?;
            if expected.is_some() {
                return Err(Error::Refused(format!(
                    "{from:?} is a folder: folders have no revision, leave expected_revision out"
                )));
            }
            if to.starts_with(&format!("{from}/")) {
                return Err(Error::Refused(format!(
                    "cannot move the folder {from:?} into itself ({to:?})"
                )));
            }
        } else if ext_of(from) != ext_of(&to) {
            return Err(Error::Refused(format!(
                "cannot move {from:?} to {to:?}: keep the extension .{} (a move cannot change the file's type)",
                ext_of(from)
            )));
        }
        let lock = self.lock()?;
        let current = if is_dir {
            None
        } else {
            let (_, current) = vaultdb_write::fsx::read_rev(&from_full)
                .map_err(io_err(from))?
                .ok_or_else(|| Error::NotFound(from.to_string()))?;
            if let Some(exp) = expected
                && exp != current
            {
                return Err(Error::Conflict {
                    path: from.into(),
                    expected: exp.into(),
                    current: Some(current),
                    proposal: None,
                });
            }
            Some(current)
        };
        // A different case of the same name is the same file on some
        // filesystems; anything else at `to` is someone else's, except an
        // empty folder waiting for a folder (Obsidian leaves those behind).
        if let Ok(m) = std::fs::symlink_metadata(&to_full)
            && !to.eq_ignore_ascii_case(from)
        {
            let empty =
                m.is_dir() && std::fs::read_dir(&to_full).is_ok_and(|mut d| d.next().is_none());
            if is_dir && empty {
                std::fs::remove_dir(&to_full).map_err(io_err(&to))?;
            } else if is_dir && m.is_dir() {
                return Err(Error::Refused(format!(
                    "the folder {to:?} already exists and is not empty: new_path is the \
                     moved folder's own new path, so to move {from:?} inside it, use \
                     {:?}",
                    format!("{to}/{name}")
                )));
            } else {
                return Err(Error::AlreadyExists(to));
            }
        }
        // The files and links relations must describe the vault as it is now.
        self.index.sync(false)?;
        let paths: Vec<String> = self
            .column("SELECT path FROM files")?
            .iter()
            .filter_map(|r| r.first().and_then(Json::as_str).map(String::from))
            .collect();
        let moved: HashMap<String, String> = if is_dir {
            let prefix = format!("{from}/");
            paths
                .iter()
                .filter_map(|p| {
                    p.strip_prefix(&prefix)
                        .map(|rest| (p.clone(), format!("{to}/{rest}")))
                })
                .collect()
        } else {
            [(from.to_string(), to.clone())].into()
        };

        let mut ops: Vec<TxnOp> = Vec::new();
        let mut updated: Vec<NoteLinks> = Vec::new();
        let mut unfixed: Vec<String> = Vec::new();
        let mut from_rev = current.clone();
        if opts.update_links {
            let before = Resolver::new(paths.iter().map(String::as_str));
            let after = Resolver::new(
                paths
                    .iter()
                    .map(|p| moved.get(p).map_or(p.as_str(), String::as_str)),
            );
            // Notes that link to what moved, the moved notes themselves, and
            // notes with a link a new name or path could redirect.
            let new_stems: std::collections::HashSet<String> =
                moved.values().map(|p| stem_of(p).to_lowercase()).collect();
            let mut sources: Vec<String> = self
                .column(
                    "SELECT DISTINCT path, target, resolved FROM links WHERE status = 'resolved'",
                )?
                .iter()
                .filter(|r| {
                    let t = r[1].as_str().unwrap_or("");
                    r[2].as_str().is_some_and(|x| moved.contains_key(x))
                        || new_stems.contains(&stem_of(t).to_lowercase())
                })
                .filter_map(|r| r[0].as_str().map(String::from))
                .collect();
            sources.extend(moved.keys().filter(|p| is_md(p)).cloned());
            sources.sort();
            sources.dedup();
            for src in &sources {
                let full = self.root.join(src);
                let Some((bytes, rev)) =
                    vaultdb_write::fsx::read_rev(&full).map_err(io_err(src))?
                else {
                    continue;
                };
                let Ok(text) = String::from_utf8(bytes) else {
                    continue;
                };
                let src_after = moved.get(src).map_or(src.as_str(), String::as_str);
                let r = relink(&text, src, src_after, &before, &after, &moved);
                for u in &r.unfixed {
                    unfixed.push(format!("{src} line {}: {} ({})", u.line, u.text, u.reason));
                }
                if r.content == text {
                    continue;
                }
                let new_rev = vaultdb_core::revision(r.content.as_bytes());
                ops.push(TxnOp::Write {
                    path: src.clone(),
                    expected: rev,
                    content: r.content.into_bytes().into(),
                });
                if src == from {
                    from_rev = Some(new_rev.clone());
                }
                updated.push(NoteLinks {
                    path: src_after.to_string(),
                    revision: new_rev,
                    changes: r.changes,
                });
            }
            if !unfixed.is_empty() && !opts.allow_unfixed_links {
                return Err(Error::LinksNotUpdated {
                    path: from.to_string(),
                    links: unfixed,
                });
            }
        }
        ops.push(match &from_rev {
            Some(rev) => TxnOp::Move {
                from: from.to_string(),
                to: to.clone(),
                expected: rev.clone(),
            },
            None => TxnOp::MoveDir {
                from: from.to_string(),
                to: to.clone(),
            },
        });
        let preserved = self.commit(&lock, &ops)?;
        drop(lock);
        let index_warning = self.sync_ops(&ops, &preserved);
        let mentions = self.mentions(from, &to, is_dir);
        Ok(Moved {
            from: from.to_string(),
            to,
            revision: from_rev,
            files: moved.len(),
            updated,
            unfixed,
            mentions,
            preserved,
            index_warning,
        })
    }

    /// Delete a file or a folder: into the vault's `.trash/` folder (keeping
    /// its path there), or, for a file, permanently. Links to it are left as
    /// they are.
    pub fn delete_path(
        &mut self,
        rel: &str,
        expected: Option<&str>,
        permanent: bool,
    ) -> Result<Deleted> {
        let rel = rel.trim_end_matches('/');
        let full = self.resolve(rel, false)?;
        let is_dir = std::fs::symlink_metadata(&full).is_ok_and(|m| m.is_dir());
        if is_dir {
            self.folder_ok(rel)?;
            if permanent {
                return Err(Error::Refused(format!(
                    "{rel:?} is a folder: VaultDB moves folders to {TRASH}/ only; \
                     leave permanent out (empty the trash in Obsidian to delete for good)"
                )));
            }
            if expected.is_some() {
                return Err(Error::Refused(format!(
                    "{rel:?} is a folder: folders have no revision, leave expected_revision out"
                )));
            }
        }
        let lock = self.lock()?;
        let current = if is_dir {
            None
        } else {
            let (_, current) = vaultdb_write::fsx::read_rev(&full)
                .map_err(io_err(rel))?
                .ok_or_else(|| Error::NotFound(rel.to_string()))?;
            if let Some(exp) = expected
                && exp != current
            {
                return Err(Error::Conflict {
                    path: rel.into(),
                    expected: exp.into(),
                    current: Some(current),
                    proposal: None,
                });
            }
            Some(current)
        };
        let trash = if permanent {
            None
        } else {
            Some(self.trash_path(rel, is_dir)?)
        };
        let op = match (&trash, current) {
            (None, Some(current)) => TxnOp::Delete {
                path: rel.to_string(),
                expected: current,
            },
            (Some(t), Some(current)) => TxnOp::Move {
                from: rel.to_string(),
                to: t.clone(),
                expected: current,
            },
            (Some(t), None) => TxnOp::MoveDir {
                from: rel.to_string(),
                to: t.clone(),
            },
            (None, None) => unreachable!("permanent folder deletes are refused above"),
        };
        let preserved = self.commit(&lock, std::slice::from_ref(&op))?;
        drop(lock);
        // Notes that stay and link to what was deleted (read before the
        // index catches up with the delete).
        let prefix = format!("{rel}/");
        let gone = |p: &str| p == rel || (is_dir && p.starts_with(&prefix));
        let mut linked_from: Vec<String> = self
            .column("SELECT DISTINCT path, resolved FROM links WHERE status = 'resolved'")
            .unwrap_or_default()
            .iter()
            .filter(|r| r[1].as_str().is_some_and(gone))
            .filter_map(|r| r[0].as_str().filter(|p| !gone(p)).map(String::from))
            .collect();
        linked_from.sort();
        linked_from.dedup();
        let index_warning = self.sync_ops(&[op], &preserved);
        Ok(Deleted {
            path: rel.to_string(),
            trash,
            linked_from,
            preserved,
            index_warning,
        })
    }

    /// A free path for `rel` under `.trash/`: `Name.md`, `Name 1.md`, …
    pub(crate) fn trash_path(&self, rel: &str, is_dir: bool) -> Result<String> {
        let trash = self.root.join(TRASH);
        if std::fs::symlink_metadata(&trash)
            .is_ok_and(|m| !m.is_dir() || m.file_type().is_symlink())
        {
            return Err(Error::Protected(format!(
                "{TRASH} is not a folder of the vault; delete permanently instead"
            )));
        }
        // Never through a symbolic link inside the trash.
        let mut a = trash.clone();
        for part in rel.split('/').take(rel.split('/').count() - 1) {
            a.push(part);
            if std::fs::symlink_metadata(&a).is_ok_and(|m| m.file_type().is_symlink()) {
                return Err(Error::OutsideVault(format!("{TRASH}/{rel}")));
            }
        }
        let (dir, name) = rel.rsplit_once('/').map_or(("", rel), |(d, n)| (d, n));
        let (stem, ext) = match name.rsplit_once('.') {
            Some((s, e)) if !s.is_empty() && !is_dir => (s, format!(".{e}")),
            _ => (name, String::new()),
        };
        let prefix = if dir.is_empty() {
            TRASH.to_string()
        } else {
            format!("{TRASH}/{dir}")
        };
        (0..)
            .map(|n| match n {
                0 => format!("{prefix}/{stem}{ext}"),
                n => format!("{prefix}/{stem} {n}{ext}"),
            })
            .find(|p| !self.root.join(p).exists())
            .ok_or_else(|| Error::AlreadyExists(rel.to_string()))
    }

    /// Bring the index up to date with what `ops` changed, plus the conflict
    /// copies `preserved` that the commit made; the index's error, if any,
    /// as text. Only those paths are read (a folder move syncs the vault).
    pub(crate) fn sync_ops(&mut self, ops: &[TxnOp], preserved: &[String]) -> Option<String> {
        let mut paths: Vec<&str> = preserved.iter().map(String::as_str).collect();
        for op in ops {
            match op {
                TxnOp::Write { path, .. }
                | TxnOp::Create { path, .. }
                | TxnOp::Delete { path, .. } => paths.push(path),
                TxnOp::Move { from, to, .. } => paths.extend([from.as_str(), to.as_str()]),
                TxnOp::MoveDir { .. } => {
                    return self.index.sync(false).err().map(|e| e.to_string());
                }
            }
        }
        let synced = self.index.sync_paths(&paths);
        // A delete without the trash is for good: what the index held of
        // the file must not stay readable in the log or the image cache. The
        // index file itself overwrites deleted content (secure_delete).
        let deleted: Vec<&str> = ops
            .iter()
            .filter_map(|op| match op {
                TxnOp::Delete { path, .. } => Some(path.as_str()),
                _ => None,
            })
            .collect();
        if deleted.is_empty() {
            return synced.err().map(|e| e.to_string());
        }
        let mut warnings: Vec<String> = synced.err().map(|e| e.to_string()).into_iter().collect();
        if warnings.is_empty()
            && let Err(e) = self.index.scrub_deleted(deleted.iter().any(|p| is_md(p)))
        {
            warnings.push(e.to_string());
        }
        if let Err(e) = self.prune_images() {
            warnings.push(format!("scaled images of deleted files: {e}"));
        }
        (!warnings.is_empty()).then(|| warnings.join("; "))
    }

    /// Commit `ops` as one transaction. Returns the conflict copies of late
    /// writes by other programs.
    pub(crate) fn commit(
        &mut self,
        lock: &vaultdb_write::VaultLock,
        ops: &[TxnOp],
    ) -> Result<Vec<String>> {
        let intents: Vec<Intent> = ops
            .iter()
            .map(|op| match op {
                TxnOp::Write { path, content, .. } | TxnOp::Create { path, content } => {
                    Intent::Write {
                        path: path.clone(),
                        revision: content.revision(),
                    }
                }
                TxnOp::Delete { path, .. } => Intent::Delete { path: path.clone() },
                TxnOp::Move { from, to, .. } => Intent::Move {
                    from: from.clone(),
                    to: to.clone(),
                },
                TxnOp::MoveDir { from, to } => Intent::MoveDir {
                    from: from.clone(),
                    to: to.clone(),
                },
            })
            .collect();
        let ids = self.expect(&intents);
        let out = self.commit_ops(lock, ops);
        if out.is_err() {
            self.forget(&ids);
        }
        out
    }

    fn commit_ops(
        &mut self,
        lock: &vaultdb_write::VaultLock,
        ops: &[TxnOp],
    ) -> Result<Vec<String>> {
        let ops_dir = self.root.join(vaultdb_core::OPS_DIR);
        let out = txn::commit(&self.root, &ops_dir, lock, ops).map_err(|e| Error::Io {
            path: ops.first().map_or_else(String::new, op_path),
            source: e,
        })?;
        match out {
            TxnOutcome::Committed { preserved } => {
                if !preserved.is_empty() {
                    eprintln!(
                        "vaultdb: late writes by another program were kept in: {}",
                        preserved.join(", ")
                    );
                }
                Ok(preserved)
            }
            TxnOutcome::Conflict {
                path,
                expected,
                current,
                proposal,
                unresolved,
            } => {
                if proposal.is_some() || !unresolved.is_empty() {
                    let _ = self.index.sync(false);
                }
                if !unresolved.is_empty() {
                    return Err(Error::Interrupted(format!(
                        "another program changed {path} during the change, so it was undone; \
                         but {}",
                        unresolved.join("; ")
                    )));
                }
                match expected {
                    Some(expected) => Err(Error::Conflict {
                        path,
                        expected,
                        current,
                        proposal,
                    }),
                    None => Err(Error::AlreadyExists(path)),
                }
            }
        }
    }

    /// Plain mentions of the old name (or, for a move that keeps the name,
    /// the old folder and name) left in the vault's notes. Occurrences that
    /// are part of the new name or path do not count.
    fn mentions(&self, from: &str, to: &str, is_dir: bool) -> Vec<Mention> {
        let name = |p: &str| {
            if is_dir {
                p.rsplit('/').next().unwrap_or(p).to_string()
            } else {
                stem_of(p).to_string()
            }
        };
        let (old, new) = if is_dir && name(from) != name(to) {
            (name(from), name(to))
        } else if is_dir && from.contains('/') {
            (from.to_string(), to.to_string())
        } else if is_dir {
            return Vec::new();
        } else if stem_of(from) != stem_of(to) {
            (stem_of(from).to_string(), stem_of(to).to_string())
        } else if from.contains('/') {
            (strip_ext(from), strip_ext(to))
        } else {
            return Vec::new();
        };
        let word = |s: &str| format!(r"(^|[^\w]){}($|[^\w])", regex::escape(s));
        let Ok(old_re) = regex::Regex::new(&word(&old)) else {
            return Vec::new();
        };
        // The new name as written in wikilinks, and encoded in Markdown links.
        let new_re = regex::Regex::new(&format!(
            "{}|{}",
            regex::escape(&new),
            regex::escape(&new.replace(' ', "%20"))
        ))
        .ok();
        let o = GrepOptions {
            pattern: &word(&old),
            regex: true,
            case_sensitive: true,
            filter: None,
            params: None,
            context: 0,
            limit: usize::MAX,
        };
        let Ok(found) = self.grep(&o) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        let mut cache: HashMap<String, Vec<String>> = HashMap::new();
        for h in found.hits {
            let lines = cache.entry(h.path.clone()).or_insert_with(|| {
                std::fs::read_to_string(self.root.join(&h.path))
                    .map(|c| c.lines().map(String::from).collect())
                    .unwrap_or_default()
            });
            let Some(line) = lines.get(h.line - 1) else {
                continue;
            };
            let rest = match &new_re {
                Some(r) => r.replace_all(line, " ").into_owned(),
                None => line.clone(),
            };
            if old_re.is_match(&rest) {
                let text: String = line.trim().chars().take(200).collect();
                out.push(Mention {
                    path: h.path,
                    line: h.line,
                    text,
                });
                if out.len() == MENTIONS {
                    break;
                }
            }
        }
        out
    }
}

fn strip_ext(p: &str) -> String {
    match p.rsplit_once('.') {
        Some((s, _)) if !s.ends_with('/') && !s.is_empty() => s.to_string(),
        _ => p.to_string(),
    }
}

fn op_path(op: &TxnOp) -> String {
    match op {
        TxnOp::Write { path, .. } | TxnOp::Create { path, .. } | TxnOp::Delete { path, .. } => {
            path.clone()
        }
        TxnOp::Move { from, .. } | TxnOp::MoveDir { from, .. } => from.clone(),
    }
}

/// Finish or undo transactions a stopped VaultDB process left behind.
pub(crate) fn recover(vault: &Vault, lock: &vaultdb_write::VaultLock) -> Result<()> {
    let ops_dir = vault.root.join(vaultdb_core::OPS_DIR);
    let r = txn::recover(&vault.root, &ops_dir, lock).map_err(|e| Error::Io {
        path: ".vaultdb/transactions".into(),
        source: e,
    })?;
    if r.rolled_back + r.cleaned > 0 {
        eprintln!(
            "vaultdb: finished {} and undid {} interrupted change(s)",
            r.cleaned, r.rolled_back
        );
    }
    for u in &r.unresolved {
        eprintln!("vaultdb: {u}");
    }
    Ok(())
}
