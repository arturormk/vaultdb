//! Full-text search (D3): rank documents with FTS5/BM25 over title,
//! properties and body, then locate the best-matching section of each.

pub mod analyzer;
pub mod syntax;
pub mod tokenizer;

use rusqlite::{Connection, params};
use std::collections::HashMap;

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: String,
    /// Best-matching section; empty when only the title or properties matched.
    pub heading: String,
    pub line_start: usize,
    pub line_end: usize,
    /// Matched words in `[brackets]`.
    pub snippet: String,
    pub score: f64,
}

/// Run a search. `restrict` is SQL selecting allowed paths (already rewritten).
pub fn search(
    conn: &Connection,
    query: &str,
    restrict: Option<&str>,
    limit: usize,
) -> Result<Vec<Hit>, String> {
    let parsed = syntax::parse(query)?;
    let doc_query = syntax::to_fts5_boosted(&parsed);
    let section_query = syntax::to_fts5(&syntax::any_positive(&parsed));
    let e = |e: rusqlite::Error| e.to_string();
    let sql = format!(
        "SELECT d.id, d.path, d.body_line, d.lines, bm25(docs_fts, 10.0, 3.0, 1.0) AS score
         FROM docs_fts JOIN documents_t d ON d.id = docs_fts.rowid
         WHERE docs_fts MATCH ?1 {}
         ORDER BY score LIMIT ?2",
        restrict
            .map(|r| format!("AND d.path IN ({r})"))
            .unwrap_or_default()
    );
    let mut st = conn.prepare(&sql).map_err(e)?;
    let docs: Vec<(i64, String, i64, i64, f64)> = st
        .query_map(params![doc_query, limit as i64], |r| {
            Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
        })
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)?;
    let mut best: HashMap<i64, (i64, f64)> = HashMap::new();
    if !docs.is_empty() {
        let ids = docs
            .iter()
            .map(|d| d.0.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let mut st = conn
            .prepare(&format!(
                "SELECT s.id, s.doc_id, bm25(sections_fts, 5.0, 1.0)
                 FROM sections_fts JOIN sections_t s ON s.id = sections_fts.rowid
                 WHERE sections_fts MATCH ?1 AND s.doc_id IN ({ids})"
            ))
            .map_err(e)?;
        let rows = st
            .query_map([&section_query], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                ))
            })
            .map_err(e)?;
        for row in rows {
            let (sid, did, score) = row.map_err(e)?;
            let b = best.entry(did).or_insert((sid, score));
            if score < b.1 {
                *b = (sid, score);
            }
        }
    }
    let mut sec = conn
        .prepare(
            "SELECT s.heading, s.line_start, s.line_end, coalesce(snippet(sections_fts, 1, '[', ']', '…', 12), '')
             FROM sections_fts JOIN sections_t s ON s.id = sections_fts.rowid
             WHERE sections_fts MATCH ?1 AND sections_fts.rowid = ?2",
        )
        .map_err(e)?;
    let mut out = Vec::new();
    for (id, path, body_line, lines, score) in docs {
        let found = best.get(&id).and_then(|(sid, _)| {
            sec.query_row(params![section_query, sid], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })
            .ok()
        });
        let (heading, a, b, snippet): (String, i64, i64, String) = found.unwrap_or_else(|| {
            (
                String::new(),
                body_line,
                lines.max(body_line),
                String::new(),
            )
        });
        out.push(Hit {
            path,
            heading,
            line_start: a as usize,
            line_end: b as usize,
            snippet,
            score: -score,
        });
    }
    Ok(out)
}
