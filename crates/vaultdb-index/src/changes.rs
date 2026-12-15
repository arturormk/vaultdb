//! The change log (D31): what each sync found changed in the vault, kept in
//! the index so clients can follow changes with a cursor instead of
//! comparing the whole vault themselves.
//!
//! - Each sync appends one event per file that was created, modified,
//!   deleted or moved, in the transaction that updates the index. A save
//!   that leaves the content as it was records nothing. The first sync of a
//!   new index records nothing either: it is the starting point.
//! - VaultDB's own writes announce themselves first ([`Intent`]): the sync
//!   that finds them marks their events `origin: vaultdb`, and pairs their
//!   moves exactly. Everything else is `external`.
//! - A move made outside VaultDB reaches the sync as one path gone and one
//!   new: when their revisions match, and no other file of the same
//!   revision makes it ambiguous, they are recorded as one `moved` event.
//! - The index is disposable (C1), so a cursor names the log it belongs to.
//!   A cursor from a rebuilt index, or older than the events kept, gets
//!   `reset`: the client reads the state again and continues from the new
//!   cursor.

use std::collections::{HashMap, HashSet};
use std::time::{SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, params};

use crate::{Error, Result};

/// Events are kept this long...
const KEEP_DAYS: i64 = 7;
/// ...and at most this many.
const KEEP_EVENTS: i64 = 100_000;
/// An intent no sync has matched by then is dropped (its write failed, or
/// another program changed the file again first).
const INTENT_TTL_NS: i64 = 120 * 1_000_000_000;

/// A write VaultDB is about to make. Paths are vault-relative.
#[derive(Debug, Clone, PartialEq)]
pub enum Intent {
    /// Create or replace `path` with content at `revision`.
    Write { path: String, revision: String },
    /// Delete `path`.
    Delete { path: String },
    /// Rename the file `from` to `to` (`to` may be outside the indexed
    /// vault, such as `.trash/`: the file is then deleted).
    Move { from: String, to: String },
    /// Rename the folder `from`, with everything in it, to `to`.
    MoveDir { from: String, to: String },
}

/// One change to one file.
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub seq: i64,
    /// `created`, `modified`, `deleted` or `moved`.
    pub kind: String,
    /// The file's path (after a move, its new path).
    pub path: String,
    /// Before a move, the old path.
    pub old_path: Option<String>,
    /// The new revision (none for a deletion).
    pub revision: Option<String>,
    /// The revision before (none for a creation).
    pub previous_revision: Option<String>,
    /// `vaultdb` (a VaultDB write) or `external`.
    pub origin: String,
    /// When the sync recorded it (UTC, `2026-12-15T10:00:00Z`).
    pub at: String,
}

/// Changes after a cursor.
#[derive(Debug, Clone, PartialEq)]
pub struct Changes {
    pub changes: Vec<Change>,
    /// Where to continue: pass it as `since` next time.
    pub cursor: String,
    /// More changes are waiting than `limit` allowed.
    pub more: bool,
    /// The cursor is not usable (the index was rebuilt, or the changes after
    /// it are no longer kept): read the state again, then continue from
    /// `cursor`.
    pub reset: bool,
}

/// What one sync saw, before it is recorded.
#[derive(Debug, Default)]
pub(crate) struct Seen {
    /// Path and revision of files that are gone.
    pub removed: Vec<(String, String)>,
    /// Path and revision of new files.
    pub created: Vec<(String, String)>,
    /// Path, old and new revision of files whose content changed.
    pub modified: Vec<(String, String, String)>,
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as i64)
}

/// An id for a new log: different for every index file ever created.
pub(crate) fn new_log_id(root: &std::path::Path) -> String {
    let seed = format!("{}:{}:{}", now_ns(), std::process::id(), root.display());
    let rev = vaultdb_core::revision(seed.as_bytes());
    let hex = rev.rsplit(':').next().unwrap_or(&rev);
    hex[..16.min(hex.len())].to_string()
}

/// Record that VaultDB is about to make these writes. Returns the rows to
/// [`forget`] if the write does not happen.
pub(crate) fn expect(conn: &Connection, intents: &[Intent]) -> Result<Vec<i64>> {
    let at = now_ns();
    let tx = conn.unchecked_transaction()?;
    let mut ids = Vec::with_capacity(intents.len());
    {
        let mut st = tx.prepare(
            "INSERT INTO intents_t (kind, path, old_path, revision, at_ns) VALUES (?1, ?2, ?3, ?4, ?5)",
        )?;
        for i in intents {
            let (kind, path, old, rev) = match i {
                Intent::Write { path, revision } => ("write", path, None, Some(revision)),
                Intent::Delete { path } => ("delete", path, None, None),
                Intent::Move { from, to } => ("move", to, Some(from), None),
                Intent::MoveDir { from, to } => ("movedir", to, Some(from), None),
            };
            st.execute(params![kind, path, old, rev, at])?;
            ids.push(tx.last_insert_rowid());
        }
    }
    tx.commit()?;
    Ok(ids)
}

pub(crate) fn forget(conn: &Connection, ids: &[i64]) -> Result<()> {
    let mut st = conn.prepare("DELETE FROM intents_t WHERE id = ?1")?;
    for id in ids {
        st.execute([id])?;
    }
    Ok(())
}

struct IntentRow {
    id: i64,
    kind: String,
    path: String,
    old_path: Option<String>,
    revision: Option<String>,
}

/// One event, not yet numbered.
struct Event {
    kind: &'static str,
    path: String,
    old_path: Option<String>,
    revision: Option<String>,
    previous: Option<String>,
    vaultdb: bool,
}

fn file_name(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

/// Turn what a sync saw into events and append them to the log. With
/// `baseline` (the first sync of a new index) nothing is recorded.
pub(crate) fn record(conn: &Connection, seen: Seen, baseline: bool) -> Result<()> {
    conn.execute(
        "DELETE FROM intents_t WHERE at_ns < ?1",
        [now_ns() - INTENT_TTL_NS],
    )?;
    if baseline {
        conn.execute("DELETE FROM intents_t", [])?;
        return Ok(());
    }
    if seen.removed.is_empty() && seen.created.is_empty() && seen.modified.is_empty() {
        return prune(conn);
    }
    let intents: Vec<IntentRow> = {
        let mut st =
            conn.prepare("SELECT id, kind, path, old_path, revision FROM intents_t ORDER BY id")?;
        st.query_map([], |r| {
            Ok(IntentRow {
                id: r.get(0)?,
                kind: r.get(1)?,
                path: r.get(2)?,
                old_path: r.get(3)?,
                revision: r.get(4)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?
    };
    let mut used: HashSet<i64> = HashSet::new();
    let mut removed: HashMap<String, String> = seen.removed.into_iter().collect();
    let mut created: HashMap<String, String> = seen.created.into_iter().collect();
    let mut events: Vec<Event> = Vec::new();

    // 1. VaultDB's moves, paired by the paths it named. A move out of the
    //    indexed vault (into `.trash/`) is a deletion.
    for i in &intents {
        let Some(from) = &i.old_path else { continue };
        let pairs: Vec<(String, String)> = match i.kind.as_str() {
            "move" => vec![(from.clone(), i.path.clone())],
            "movedir" => {
                let prefix = format!("{from}/");
                removed
                    .keys()
                    .filter_map(|p| {
                        p.strip_prefix(&prefix)
                            .map(|rest| (p.clone(), format!("{}/{rest}", i.path)))
                    })
                    .collect()
            }
            _ => continue,
        };
        for (old, new) in pairs {
            let Some(previous) = removed.remove(&old) else {
                continue;
            };
            used.insert(i.id);
            match created.remove(&new) {
                Some(revision) => events.push(Event {
                    kind: "moved",
                    path: new,
                    old_path: Some(old),
                    revision: Some(revision),
                    previous: Some(previous),
                    vaultdb: true,
                }),
                None => events.push(Event {
                    kind: "deleted",
                    path: old,
                    old_path: None,
                    revision: None,
                    previous: Some(previous),
                    vaultdb: true,
                }),
            }
        }
    }

    // 2. VaultDB's other writes: they are what they say, never a move.
    let mut take = |kind: &str, path: &str, revision: Option<&str>| -> bool {
        let hit = intents.iter().find(|i| {
            !used.contains(&i.id)
                && i.kind == kind
                && i.path == path
                && (revision.is_none() || i.revision.as_deref() == revision)
        });
        hit.map(|i| used.insert(i.id)).is_some()
    };
    let mut own_removed: Vec<(String, String)> = Vec::new();
    removed.retain(|p, rev| {
        let own = take("delete", p, None);
        if own {
            own_removed.push((p.clone(), rev.clone()));
        }
        !own
    });
    let mut own_created: Vec<(String, String)> = Vec::new();
    created.retain(|p, rev| {
        let own = take("write", p, Some(rev)) || vaultdb_core::is_conflict_copy(p);
        if own {
            own_created.push((p.clone(), rev.clone()));
        }
        !own
    });
    let modified: Vec<(String, String, String, bool)> = seen
        .modified
        .into_iter()
        .map(|(p, old, new)| {
            let own = take("write", &p, Some(&new));
            (p, old, new, own)
        })
        .collect();

    // 3. Moves made outside VaultDB: a path gone and a path new with the
    //    same content, when nothing else makes the pairing ambiguous.
    let mut by_rev: HashMap<&str, (Vec<&str>, Vec<&str>)> = HashMap::new();
    for (p, r) in &removed {
        by_rev.entry(r).or_default().0.push(p);
    }
    for (p, r) in &created {
        by_rev.entry(r).or_default().1.push(p);
    }
    let mut moves: Vec<(String, String, String)> = Vec::new();
    for (rev, (gone, new)) in &by_rev {
        if gone.is_empty() || new.is_empty() {
            continue;
        }
        if gone.len() == 1 && new.len() == 1 {
            moves.push((gone[0].to_string(), new[0].to_string(), rev.to_string()));
            continue;
        }
        // Several files with this content: pair those whose name is
        // unique on both sides (a folder moved or renamed).
        let count = |v: &[&str], n: &str| v.iter().filter(|p| file_name(p) == n).count();
        for g in gone {
            let n = file_name(g);
            if count(gone, n) == 1
                && count(new, n) == 1
                && let Some(c) = new.iter().find(|p| file_name(p) == n)
            {
                moves.push((g.to_string(), c.to_string(), rev.to_string()));
            }
        }
    }
    for (old, new, rev) in moves {
        removed.remove(&old);
        created.remove(&new);
        events.push(Event {
            kind: "moved",
            path: new,
            old_path: Some(old),
            revision: Some(rev.clone()),
            previous: Some(rev),
            vaultdb: false,
        });
    }

    // 4. The rest.
    let deleted = own_removed
        .into_iter()
        .map(|x| (x, true))
        .chain(removed.into_iter().map(|x| (x, false)));
    for ((path, previous), vaultdb) in deleted {
        events.push(Event {
            kind: "deleted",
            path,
            old_path: None,
            revision: None,
            previous: Some(previous),
            vaultdb,
        });
    }
    let new = own_created
        .into_iter()
        .map(|x| (x, true))
        .chain(created.into_iter().map(|x| (x, false)));
    for ((path, revision), vaultdb) in new {
        events.push(Event {
            kind: "created",
            path,
            old_path: None,
            revision: Some(revision),
            previous: None,
            vaultdb,
        });
    }
    for (path, old, new, vaultdb) in modified {
        events.push(Event {
            kind: "modified",
            path,
            old_path: None,
            revision: Some(new),
            previous: Some(old),
            vaultdb,
        });
    }

    // One sync's events are simultaneous; list them in a stable order.
    events.sort_by(|a, b| a.path.cmp(&b.path).then(a.kind.cmp(b.kind)));
    {
        let mut st = conn.prepare(
            "INSERT INTO changes_t (at, kind, path, old_path, revision, previous_revision, origin)
             VALUES (strftime('%Y-%m-%dT%H:%M:%SZ', 'now'), ?1, ?2, ?3, ?4, ?5, ?6)",
        )?;
        for e in &events {
            st.execute(params![
                e.kind,
                e.path,
                e.old_path,
                e.revision,
                e.previous,
                if e.vaultdb { "vaultdb" } else { "external" },
            ])?;
        }
    }
    let mut st = conn.prepare("DELETE FROM intents_t WHERE id = ?1")?;
    for id in used {
        st.execute([id])?;
    }
    prune(conn)
}

/// Drop events older than [`KEEP_DAYS`] or beyond the last [`KEEP_EVENTS`],
/// remembering the newest one dropped: cursors before it must reset.
fn prune(conn: &Connection) -> Result<()> {
    let last = last_seq(conn)?;
    let by_count = last - KEEP_EVENTS;
    // Events are in time order, so the first one young enough ends the scan.
    let by_age: Option<i64> = conn
        .query_row(
            &format!(
                "SELECT seq FROM changes_t
                 WHERE at >= strftime('%Y-%m-%dT%H:%M:%SZ', 'now', '-{KEEP_DAYS} days')
                 ORDER BY seq LIMIT 1"
            ),
            [],
            |r| r.get(0),
        )
        .optional()?;
    // Every event is older than that: all of them go.
    let by_age = by_age.map_or(last, |s| s - 1);
    let upto = by_count.max(by_age);
    if upto <= floor(conn)? {
        return Ok(());
    }
    conn.execute("DELETE FROM changes_t WHERE seq <= ?1", [upto])?;
    conn.execute(
        "INSERT INTO meta VALUES ('changes_floor', ?1)
         ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        [upto.to_string()],
    )?;
    Ok(())
}

/// The newest event's number (0 if none was ever recorded). AUTOINCREMENT
/// keeps it even after the events are pruned.
fn last_seq(conn: &Connection) -> Result<i64> {
    Ok(conn
        .query_row(
            "SELECT seq FROM sqlite_sequence WHERE name = 'changes_t'",
            [],
            |r| r.get::<_, i64>(0),
        )
        .optional()?
        .unwrap_or(0))
}

/// Events up to this number are no longer kept.
fn floor(conn: &Connection) -> Result<i64> {
    Ok(crate::meta(conn, "changes_floor")
        .and_then(|v| v.parse().ok())
        .unwrap_or(0))
}

/// Changes after `since`, in `folder` (a vault-relative folder; `None` or
/// `""` for the whole vault), at most `limit`. With no `since`, only the
/// current cursor.
pub(crate) fn read(
    conn: &Connection,
    since: Option<&str>,
    folder: Option<&str>,
    limit: usize,
) -> Result<Changes> {
    let log = crate::meta(conn, "log_id").unwrap_or_default();
    // Read the end first: events recorded meanwhile wait for the next call,
    // so the cursor never passes an event that was not returned.
    let last = last_seq(conn)?;
    let floor = floor(conn)?;
    let cursor = |seq: i64| format!("{log}:{seq}");
    let empty = |reset| Changes {
        changes: Vec::new(),
        cursor: cursor(last),
        more: false,
        reset,
    };
    let Some(since) = since else {
        return Ok(empty(false));
    };
    let from = match since.rsplit_once(':') {
        Some((id, seq)) if !id.is_empty() => match seq.parse::<i64>() {
            Ok(seq) if seq >= 0 => (id, seq),
            _ => return Err(bad_cursor(since)),
        },
        _ => return Err(bad_cursor(since)),
    };
    if from.0 != log || from.1 < floor || from.1 > last {
        return Ok(empty(true));
    }
    let prefix = match folder.map(|f| f.trim_matches('/')) {
        Some(f) if !f.is_empty() => Some(format!("{f}/")),
        _ => None,
    };
    let mut st = conn.prepare(
        "SELECT seq, kind, path, old_path, revision, previous_revision, origin, at FROM changes_t
         WHERE seq > ?1 AND seq <= ?2
           AND (?3 IS NULL OR substr(path, 1, length(?3)) = ?3
                OR substr(coalesce(old_path, ''), 1, length(?3)) = ?3)
         ORDER BY seq LIMIT ?4",
    )?;
    let mut changes: Vec<Change> = st
        .query_map(params![from.1, last, prefix, limit as i64 + 1], |r| {
            Ok(Change {
                seq: r.get(0)?,
                kind: r.get(1)?,
                path: r.get(2)?,
                old_path: r.get(3)?,
                revision: r.get(4)?,
                previous_revision: r.get(5)?,
                origin: r.get(6)?,
                at: r.get(7)?,
            })
        })?
        .collect::<std::result::Result<_, _>>()?;
    let more = changes.len() > limit;
    changes.truncate(limit);
    let next = if more {
        changes.last().map_or(from.1, |c| c.seq)
    } else {
        last
    };
    Ok(Changes {
        changes,
        cursor: cursor(next),
        more,
        reset: false,
    })
}

fn bad_cursor(since: &str) -> Error {
    Error::Query(format!(
        "{since:?} is not a cursor: pass the `cursor` a previous call returned, or null to start"
    ))
}
