//! Journaled multi-file transactions with crash recovery (§20, §33.6).
//!
//! Layout inside the vault:
//!
//! ```text
//! .vaultdb/locks/write.lock            vault-wide write lock (flock)
//! .vaultdb/transactions/<id>.journal   JSON lines: plan, "prepared", "committed"
//! <dir>/.vaultdb-<id>-<i>.tmp          temp beside each target (same directory,
//!                                      so same filesystem; holds the new content
//!                                      before the swap, the old one after)
//! ```
//!
//! Commit: lock → verify → journal plan → write + fsync temps → "prepared" →
//! swap each file (RENAME_EXCHANGE; displaced content verified) → fsync dirs →
//! "committed" → delete temps and journal → unlock.
//!
//! Recovery does not trust per-step journal records. It looks at what is
//! actually at each target and temp path and compares hashes with the plan,
//! so a crash between any two system calls is handled the same way:
//! no "committed" record → roll back; "committed" → just clean up.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, Write};
use std::path::{Path, PathBuf};

use serde_json::{Value as Json, json};

use crate::fsx::{self, R, rev};

pub enum Op {
    Write {
        path: PathBuf,
        expected: String,
        bytes: Vec<u8>,
    },
    Create {
        path: PathBuf,
        bytes: Vec<u8>,
    },
    Delete {
        path: PathBuf,
        expected: String,
    },
}

impl Op {
    fn path(&self) -> &Path {
        match self {
            Op::Write { path, .. } | Op::Create { path, .. } | Op::Delete { path, .. } => path,
        }
    }
}

#[derive(Debug, PartialEq)]
pub enum Outcome {
    Committed,
    /// Nothing changed in the vault except, possibly, a conflict copy of the
    /// proposed content of `path`.
    Conflict {
        path: PathBuf,
        copy: Option<PathBuf>,
    },
}

/// Recovery report: transactions rolled back, cleaned up, or left for a human.
#[derive(Debug, Default, PartialEq)]
pub struct Recovered {
    pub rolled_back: usize,
    pub cleaned: usize,
    pub unresolved: Vec<String>,
}

pub fn lock_vault(vault: &Path) -> io::Result<File> {
    let dir = vault.join(".vaultdb/locks");
    std::fs::create_dir_all(&dir)?;
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("write.lock"))?;
    f.lock()?;
    Ok(f)
}

fn txn_dir(vault: &Path) -> PathBuf {
    vault.join(".vaultdb/transactions")
}

struct Journal(File);

impl Journal {
    fn append(&mut self, v: Json) -> io::Result<()> {
        writeln!(self.0, "{v}")?;
        self.0.sync_all()
    }
}

struct Planned<'a> {
    op: &'a Op,
    abs: PathBuf,
    tmp: PathBuf,
}

/// Commit `ops` atomically with respect to VaultDB clients. `hook` is called
/// after each durable step with the step's name (used to inject crashes).
pub fn commit(vault: &Path, mut ops: Vec<Op>, hook: &mut dyn FnMut(&str)) -> R<Outcome> {
    let _lock = lock_vault(vault)?;
    ops.sort_by(|a, b| a.path().cmp(b.path()));

    // 1. Early verification (cheap failure before any change).
    for op in &ops {
        let cur = fsx::read_rev(&vault.join(op.path()))?.map(|x| x.1);
        let ok = match op {
            Op::Write { expected, .. } | Op::Delete { expected, .. } => {
                cur.as_deref() == Some(expected.as_str())
            }
            Op::Create { .. } => cur.is_none(),
        };
        if !ok {
            return Ok(Outcome::Conflict {
                path: op.path().to_path_buf(),
                copy: None,
            });
        }
    }

    // 2. Journal the plan.
    let id = format!("{}-{}", fsx::now_stamp(), std::process::id());
    let plan: Vec<Planned> = ops
        .iter()
        .enumerate()
        .map(|(i, op)| {
            let abs = vault.join(op.path());
            let tmp = fsx::parent(&abs).join(format!(".vaultdb-{id}-{i}.tmp"));
            Planned { op, abs, tmp }
        })
        .collect();
    let jdir = txn_dir(vault);
    std::fs::create_dir_all(&jdir)?;
    let jpath = jdir.join(format!("{id}.journal"));
    let mut j = Journal(
        OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&jpath)?,
    );
    let entries: Vec<Json> = plan
        .iter()
        .map(|p| {
            let (kind, expected, new) = match p.op {
                Op::Write {
                    expected, bytes, ..
                } => ("write", Some(expected.clone()), Some(rev(bytes))),
                Op::Create { bytes, .. } => ("create", None, Some(rev(bytes))),
                Op::Delete { expected, .. } => ("delete", Some(expected.clone()), None),
            };
            json!({"kind": kind, "path": p.op.path(), "tmp": p.tmp.strip_prefix(vault).unwrap(),
                   "expected": expected, "new": new})
        })
        .collect();
    j.append(json!({"begin": id, "ops": entries}))?;
    fsx::fsync_dir(&jdir)?;
    hook("journal");

    // 3. Temps with the new content, fsynced, then "prepared".
    let mut dirs: Vec<PathBuf> = plan
        .iter()
        .map(|p| fsx::parent(&p.abs).to_path_buf())
        .collect();
    dirs.sort();
    dirs.dedup();
    for (i, p) in plan.iter().enumerate() {
        match p.op {
            Op::Write { bytes, .. } => fsx::write_new(&p.tmp, bytes, Some(&p.abs))?,
            Op::Create { bytes, .. } => fsx::write_new(&p.tmp, bytes, None)?,
            Op::Delete { .. } => continue,
        }
        hook(&format!("temp {i}"));
    }
    for d in &dirs {
        fsx::fsync_dir(d)?;
    }
    j.append(json!({"prepared": true}))?;
    hook("prepared");

    // 4. Apply. Each swap keeps the displaced file at the temp path.
    for (i, p) in plan.iter().enumerate() {
        let conflict = match p.op {
            Op::Write { expected, .. } => match fsx::exchange(&p.tmp, &p.abs) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                Err(e) => return Err(e.into()),
                Ok(()) => {
                    hook(&format!("swap {i}"));
                    fsx::read_rev(&p.tmp)?.map(|x| x.1).as_deref() != Some(expected)
                }
            },
            Op::Create { .. } => match fsx::rename_noreplace(&p.tmp, &p.abs) {
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => true,
                Err(e) => return Err(e.into()),
                Ok(()) => {
                    hook(&format!("swap {i}"));
                    false
                }
            },
            Op::Delete { expected, .. } => match fsx::rename_noreplace(&p.abs, &p.tmp) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => true,
                Err(e) => return Err(e.into()),
                Ok(()) => {
                    hook(&format!("swap {i}"));
                    fsx::read_rev(&p.tmp)?.map(|x| x.1).as_deref() != Some(expected)
                }
            },
        };
        if conflict {
            // Keep the proposal of the conflicting document, then undo everything.
            let copy = match p.op {
                Op::Write { bytes, .. } | Op::Create { bytes, .. } => {
                    let c = fsx::conflict_path(&p.abs);
                    fsx::write_new(&c, bytes, None)?;
                    Some(c)
                }
                Op::Delete { .. } => None,
            };
            let r = rollback_plan(vault, &read_plan(&jpath)?)?;
            if !r.is_empty() {
                return Err(format!("rollback left unresolved files: {r:?}").into());
            }
            j.append(json!({"rolled_back": true}))?;
            std::fs::remove_file(&jpath)?;
            return Ok(Outcome::Conflict {
                path: p.op.path().to_path_buf(),
                copy,
            });
        }
    }
    for d in &dirs {
        fsx::fsync_dir(d)?;
    }
    hook("synced");
    // (The derived index would be updated and published here, before "committed".)

    // 5. Commit point.
    j.append(json!({"committed": true}))?;
    hook("committed");

    // 6. Cleanup.
    for (i, p) in plan.iter().enumerate() {
        if p.tmp.exists() {
            std::fs::remove_file(&p.tmp)?;
            hook(&format!("clean {i}"));
        }
    }
    std::fs::remove_file(&jpath)?;
    hook("done");
    Ok(Outcome::Committed)
}

struct PlanEntry {
    kind: String,
    path: PathBuf,
    tmp: PathBuf,
    expected: Option<String>,
    new: Option<String>,
}

struct Plan {
    prepared: bool,
    committed: bool,
    entries: Vec<PlanEntry>,
}

fn read_plan(jpath: &Path) -> R<Plan> {
    let mut p = Plan {
        prepared: false,
        committed: false,
        entries: vec![],
    };
    for line in io::BufReader::new(File::open(jpath)?).lines() {
        let Ok(v) = serde_json::from_str::<Json>(&line?) else {
            break; // torn last line: the step it records did not complete
        };
        if let Some(ops) = v["ops"].as_array() {
            for o in ops {
                p.entries.push(PlanEntry {
                    kind: o["kind"].as_str().unwrap_or("").to_string(),
                    path: PathBuf::from(o["path"].as_str().unwrap_or("")),
                    tmp: PathBuf::from(o["tmp"].as_str().unwrap_or("")),
                    expected: o["expected"].as_str().map(String::from),
                    new: o["new"].as_str().map(String::from),
                });
            }
        }
        p.prepared |= v["prepared"] == true;
        p.committed |= v["committed"] == true;
    }
    Ok(p)
}

/// Undo a plan from the state on disk. Returns descriptions of files it could
/// not resolve safely (their content is kept as conflict copies).
fn rollback_plan(vault: &Path, plan: &Plan) -> R<Vec<String>> {
    let mut unresolved = Vec::new();
    for e in plan.entries.iter().rev() {
        let (abs, tmp) = (vault.join(&e.path), vault.join(&e.tmp));
        let p = fsx::read_rev(&abs)?.map(|x| x.1);
        let t = fsx::read_rev(&tmp)?.map(|x| x.1);
        let ours = |r: &Option<String>| r.is_some() && *r == e.new;
        match e.kind.as_str() {
            "write" => {
                if t.is_none() {
                    // never swapped, or already undone
                } else if ours(&p) {
                    fsx::exchange(&tmp, &abs)?; // swap back, then drop the proposal
                    std::fs::remove_file(&tmp)?;
                } else if t == e.expected {
                    // swapped, then the target changed again: keep the old content
                    let c = fsx::keep_as_conflict(&tmp, &abs)?;
                    unresolved.push(format!(
                        "{}: changed after the swap; old content kept in {}",
                        e.path.display(),
                        c.display()
                    ));
                } else {
                    std::fs::remove_file(&tmp)?; // the (possibly partial) proposal
                }
            }
            "create" => {
                if t.is_some() {
                    std::fs::remove_file(&tmp)?;
                } else if ours(&p) {
                    fsx::rename_noreplace(&abs, &tmp)?;
                    std::fs::remove_file(&tmp)?;
                }
            }
            "delete" => {
                if t.is_some() {
                    if p.is_none() {
                        fsx::rename_noreplace(&tmp, &abs)?;
                    } else {
                        let c = fsx::keep_as_conflict(&tmp, &abs)?;
                        unresolved.push(format!(
                            "{}: recreated after delete; old content kept in {}",
                            e.path.display(),
                            c.display()
                        ));
                    }
                }
            }
            k => unresolved.push(format!("{}: unknown op kind {k:?}", e.path.display())),
        }
        fsx::fsync_dir(fsx::parent(&abs))?;
    }
    Ok(unresolved)
}

/// Recover every unfinished transaction in the vault (run at startup).
pub fn recover(vault: &Path) -> R<Recovered> {
    let _lock = lock_vault(vault)?;
    let mut out = Recovered::default();
    let Ok(rd) = std::fs::read_dir(txn_dir(vault)) else {
        return Ok(out);
    };
    let mut journals: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "journal"))
        .collect();
    journals.sort();
    for jp in journals {
        let plan = read_plan(&jp)?;
        if plan.committed {
            for e in &plan.entries {
                let t = vault.join(&e.tmp);
                if t.exists() {
                    std::fs::remove_file(t)?;
                }
            }
            out.cleaned += 1;
        } else {
            // Before "prepared" nothing was swapped; the same rules just remove temps.
            let _ = plan.prepared;
            let u = rollback_plan(vault, &plan)?;
            out.unresolved.extend(u);
            out.rolled_back += 1;
        }
        std::fs::remove_file(&jp)?;
    }
    fsx::fsync_dir(&txn_dir(vault))?;
    Ok(out)
}

// ------------------------------------------------------------- crash test

/// Fixture for crash tests: three edits (one in a subdirectory), one create,
/// one delete.
pub fn fixture(vault: &Path) -> R<Vec<Op>> {
    let _ = std::fs::remove_dir_all(vault);
    std::fs::create_dir_all(vault.join("sub"))?;
    let old = [
        ("a.md", "---\nqty: 1\n---\nA\n"),
        ("b.md", "B old\n"),
        ("sub/c.md", "C old\n"),
        ("d.md", "D\n"),
    ];
    for (p, c) in old {
        std::fs::write(vault.join(p), c)?;
    }
    Ok(vec![
        Op::Write {
            path: "a.md".into(),
            expected: rev(old[0].1.as_bytes()),
            bytes: b"---\nqty: 2\n---\nA\n".to_vec(),
        },
        Op::Write {
            path: "b.md".into(),
            expected: rev(old[1].1.as_bytes()),
            bytes: b"B new\n".to_vec(),
        },
        Op::Write {
            path: "sub/c.md".into(),
            expected: rev(old[2].1.as_bytes()),
            bytes: b"C new\n".to_vec(),
        },
        Op::Create {
            path: "sub/new.md".into(),
            bytes: b"created\n".to_vec(),
        },
        Op::Delete {
            path: "d.md".into(),
            expected: rev(old[3].1.as_bytes()),
        },
    ])
}

/// Which state the fixture vault is in: "old", "new", or a description of a mix.
pub fn fixture_state(vault: &Path) -> String {
    let read = |p: &str| std::fs::read_to_string(vault.join(p)).ok();
    let old = [
        read("a.md").as_deref() == Some("---\nqty: 1\n---\nA\n"),
        read("b.md").as_deref() == Some("B old\n"),
        read("sub/c.md").as_deref() == Some("C old\n"),
        read("sub/new.md").is_none(),
        read("d.md").as_deref() == Some("D\n"),
    ];
    let new = [
        read("a.md").as_deref() == Some("---\nqty: 2\n---\nA\n"),
        read("b.md").as_deref() == Some("B new\n"),
        read("sub/c.md").as_deref() == Some("C new\n"),
        read("sub/new.md").as_deref() == Some("created\n"),
        read("d.md").is_none(),
    ];
    let mut leftovers = Vec::new();
    let mut stack = vec![vault.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d).into_iter().flatten().flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if e.path().is_dir() {
                if name != "locks" {
                    stack.push(e.path());
                }
            } else if name.ends_with(".tmp")
                || name.ends_with(".journal")
                || name.contains(".conflict.")
            {
                leftovers.push(name);
            }
        }
    }
    let base = if old.iter().all(|x| *x) {
        "old".to_string()
    } else if new.iter().all(|x| *x) {
        "new".to_string()
    } else {
        format!("MIXED old={old:?} new={new:?}")
    };
    if leftovers.is_empty() {
        base
    } else {
        format!("{base} + leftovers {leftovers:?}")
    }
}
