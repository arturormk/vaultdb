//! The engine core: one thread owns the derived index (SQLite, D2) and does all
//! writes (verify-exchange, D4). Every interface (MCP over stdio, MCP over HTTP,
//! the plain JSON API) talks to it through a [`Handle`], so they share one
//! engine (C19) and writes are serialized (§20).

use std::path::{Component, Path, PathBuf};
use std::sync::mpsc;

use query_lab::engines::{self, Cell, Engine};
use query_lab::{rewrite, vault};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value as Json;
use vaultdb_frontmatter::{Op, Value, edit};
use write_lab::cas::{self, Outcome, Strategy};
use write_lab::fsx;

pub type R<T> = Result<T, String>;

pub struct Core {
    root: PathBuf,
    engine: Box<dyn Engine>,
}

type Job = Box<dyn FnOnce(&mut Core) + Send>;

/// Cheap, cloneable access to the core thread from async code.
#[derive(Clone)]
pub struct Handle {
    tx: mpsc::Sender<Job>,
}

impl Handle {
    pub async fn call<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Core) -> T + Send + 'static,
    ) -> T {
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.tx
            .send(Box::new(move |c| {
                let _ = tx.send(f(c));
            }))
            .expect("core thread stopped");
        rx.await.expect("core thread dropped a reply")
    }
}

/// Index the vault, then serve jobs on a dedicated thread. The engine is created
/// on that thread and never leaves it.
pub fn start(root: &Path) -> Result<Handle, Box<dyn std::error::Error>> {
    let root = root.canonicalize()?;
    let (tx, rx) = mpsc::channel::<Job>();
    let (ready_tx, ready_rx) = mpsc::channel::<Result<usize, String>>();
    std::thread::Builder::new()
        .name("vaultdb-core".into())
        .spawn(move || {
            let opened = (|| -> Result<(Box<dyn Engine>, usize), Box<dyn std::error::Error>> {
                let docs = vault::read_vault(&root)?;
                let mut engine = engines::open("sqlite", None)?;
                engine.load(&docs)?;
                Ok((engine, docs.len()))
            })();
            let engine = match opened {
                Ok((engine, n)) => {
                    let _ = ready_tx.send(Ok(n));
                    engine
                }
                Err(e) => {
                    let _ = ready_tx.send(Err(e.to_string()));
                    return;
                }
            };
            let mut core = Core { root, engine };
            for job in rx {
                job(&mut core);
            }
        })?;
    let n = ready_rx.recv()??;
    eprintln!("indexed {n} notes");
    Ok(Handle { tx })
}

// ----------------------------------------------------------------- results

#[derive(Serialize, JsonSchema)]
pub struct PropertyStat {
    /// Property name as written in frontmatter.
    pub key: String,
    /// Number of notes that have it.
    pub notes: i64,
    /// Kinds seen: text, list, map, null.
    pub kinds: String,
    /// Most common values (up to three).
    pub examples: Vec<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct VaultInfo {
    pub notes: i64,
    /// Folders with their note counts, largest first (up to 30).
    pub folders: Vec<(String, i64)>,
    /// Every frontmatter property in the vault, most used first.
    pub properties: Vec<PropertyStat>,
}

#[derive(Serialize, JsonSchema)]
pub struct QueryResult {
    pub columns: Vec<String>,
    pub rows: Vec<Vec<Json>>,
    /// Rows the query produced (before the limit).
    pub total_rows: i64,
    pub truncated: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct Note {
    pub path: String,
    /// Pass this as `expected_revision` when modifying the note.
    pub revision: String,
    pub content: String,
}

#[derive(Serialize, JsonSchema)]
pub struct Written {
    pub path: String,
    /// The note's new revision.
    pub revision: String,
}

fn cell(c: &Cell) -> Json {
    match c {
        Cell::Null => Json::Null,
        Cell::Int(i) => Json::from(*i),
        Cell::Real(x) => serde_json::Number::from_f64(*x).map_or(Json::Null, Json::Number),
        Cell::Text(s) => Json::String(s.clone()),
    }
}

/// A JSON value from a client, as the YAML value to write (same type).
fn yaml_value(j: &Json) -> R<Value> {
    Ok(match j {
        Json::Null => Value::Null,
        Json::Bool(b) => Value::Bool(*b),
        Json::Number(n) => match n.as_i64() {
            Some(i) => Value::Int(i),
            None => Value::Float(n.as_f64().ok_or("number out of range")?),
        },
        Json::String(s) => Value::str(s.clone()),
        Json::Array(a) => Value::List(a.iter().map(yaml_value).collect::<R<_>>()?),
        Json::Object(o) => Value::Map(
            o.iter()
                .map(|(k, v)| Ok((k.clone(), yaml_value(v)?)))
                .collect::<R<_>>()?,
        ),
    })
}

fn sql_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}

impl Core {
    fn raw(&self, sql: &str) -> R<Vec<Vec<Cell>>> {
        self.engine.query(sql).map_err(|e| e.to_string())
    }

    pub fn info(&self) -> R<VaultInfo> {
        let n = |c: &Cell| if let Cell::Int(i) = c { *i } else { 0 };
        let t = |c: &Cell| c.to_string();
        let notes = n(&self.raw("SELECT COUNT(*) FROM documents")?[0][0]);
        let folders = self
            .raw("SELECT folder, COUNT(*) FROM documents GROUP BY folder ORDER BY 2 DESC, 1 LIMIT 30")?
            .iter()
            .map(|r| (t(&r[0]), n(&r[1])))
            .collect();
        let mut properties = Vec::new();
        for r in self.raw(
            "SELECT key, COUNT(DISTINCT path), group_concat(DISTINCT kind) FROM properties \
             WHERE idx IS NULL GROUP BY key ORDER BY 2 DESC, 1",
        )? {
            let key = t(&r[0]);
            let examples = self
                .raw(&format!(
                    "SELECT value FROM properties WHERE key = {} AND value IS NOT NULL \
                     GROUP BY value ORDER BY COUNT(*) DESC, value LIMIT 3",
                    sql_str(&key)
                ))?
                .iter()
                .map(|r| t(&r[0]))
                .collect();
            properties.push(PropertyStat {
                key,
                notes: n(&r[1]),
                kinds: t(&r[2]),
                examples,
            });
        }
        Ok(VaultInfo {
            notes,
            folders,
            properties,
        })
    }

    pub fn query(&self, sql: &str, limit: usize) -> R<QueryResult> {
        let engine_sql = rewrite::rewrite(sql)?;
        let columns = self
            .engine
            .columns(&engine_sql)
            .map_err(|e| e.to_string())?;
        let rows = self.raw(&engine_sql)?;
        let total_rows = rows.len();
        Ok(QueryResult {
            columns,
            rows: rows
                .iter()
                .take(limit)
                .map(|r| r.iter().map(cell).collect())
                .collect(),
            total_rows: total_rows as i64,
            truncated: total_rows > limit,
        })
    }

    /// Resolve a vault-relative path; refuse anything that could leave the vault.
    fn resolve(&self, rel: &str) -> R<PathBuf> {
        let p = Path::new(rel);
        if rel.is_empty() || p.components().any(|c| !matches!(c, Component::Normal(_))) {
            return Err(format!(
                "invalid path {rel:?}: use a vault-relative path like \"Folder/Note.md\""
            ));
        }
        let full = self.root.join(p);
        match full.canonicalize() {
            Ok(c) if c.starts_with(&self.root) => Ok(c),
            Ok(_) => Err(format!("{rel:?} is outside the vault")),
            Err(_) => Err(format!("no such note: {rel:?}")),
        }
    }

    pub fn read(&self, rel: &str) -> R<Note> {
        let full = self.resolve(rel)?;
        let (bytes, revision) = fsx::read_rev(&full)
            .map_err(|e| e.to_string())?
            .ok_or(format!("no such note: {rel:?}"))?;
        let content = String::from_utf8(bytes).map_err(|_| format!("{rel:?} is not UTF-8 text"))?;
        Ok(Note {
            path: rel.to_string(),
            revision,
            content,
        })
    }

    pub fn set_property(
        &mut self,
        rel: &str,
        key: &str,
        value: &Json,
        expected: &str,
    ) -> R<Written> {
        let full = self.resolve(rel)?;
        let (bytes, current) = fsx::read_rev(&full)
            .map_err(|e| e.to_string())?
            .ok_or(format!("no such note: {rel:?}"))?;
        if current != expected {
            return Err(format!(
                "conflict: {rel:?} changed since it was read (expected {expected}, current {current}). \
                 Read it again, check the change, and retry with the current revision."
            ));
        }
        let text = String::from_utf8(bytes).map_err(|_| format!("{rel:?} is not UTF-8 text"))?;
        let value = yaml_value(value)?;
        let new = edit(
            &text,
            &Op::Set {
                key: key.to_string(),
                value,
            },
        )
        .map_err(|e| format!("cannot edit frontmatter: {e}"))?;
        match cas::write_verified(&full, expected, new.as_bytes(), Strategy::VerifyExchange)
            .map_err(|e| e.to_string())?
        {
            Outcome::Committed(displaced) => {
                if let Some(d) = displaced {
                    std::thread::sleep(std::time::Duration::from_millis(20)); // late-writer grace (D4)
                    if let Ok(Some(copy)) = d.finish() {
                        eprintln!("late external write preserved in {}", copy.display());
                    }
                }
            }
            Outcome::Conflict(copy) => {
                return Err(format!(
                    "conflict: {rel:?} was modified while writing; nothing was changed{}",
                    copy.map(|c| format!(" (your version is kept in {})", c.display()))
                        .unwrap_or_default()
                ));
            }
            Outcome::Orphaned | Outcome::DisplacedPreserved(_) => {
                return Err("unexpected write outcome".into());
            }
        }
        // Read-your-writes: update the index before reporting success.
        let md = std::fs::metadata(&full).map_err(|e| e.to_string())?;
        let mtime = md
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_secs() as i64);
        let doc = vault::doc_from(rel, &new, md.len() as i64, mtime);
        self.engine.update(&doc).map_err(|e| e.to_string())?;
        Ok(Written {
            path: rel.to_string(),
            revision: fsx::rev(new.as_bytes()),
        })
    }
}
