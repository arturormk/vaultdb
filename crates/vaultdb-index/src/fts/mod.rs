//! Full-text search (D3): rank documents with FTS5/BM25 over title,
//! properties and body, then locate the best-matching section of each.
//!
//! A query is an AND of groups; words joined by `OR` form one group (see
//! [`syntax`]). When no note matches every group, the result explains why
//! (how many notes match each group) and returns the closest notes instead,
//! ranked as with [`Match::Any`] and marked as partial, so an empty result is
//! never silent.

pub mod analyzer;
pub mod syntax;
pub mod tokenizer;

use analyzer::Analyzer;
use rusqlite::{Connection, params};
use std::collections::{HashMap, HashSet};
use syntax::{Clause, Query};

/// The languages of the `vaultdb` tokenizer; must match `tokenize = ...` in
/// `schema.rs`.
const LANGS: &[&str] = &["en", "es"];

/// How the groups of a query combine.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Match {
    /// Every group must match (the default).
    #[default]
    All,
    /// Any word or phrase may match; notes matching more rank higher.
    Any,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Hit {
    pub path: String,
    /// Best-matching section; empty when only the title or properties matched.
    pub heading: String,
    pub line_start: usize,
    pub line_end: usize,
    /// Matched words in `[brackets]`: from the section, or else from the
    /// title or properties.
    pub snippet: String,
    pub score: f64,
    /// Where the query matched: `title`, `properties.<key>`, `text`.
    pub matched: Vec<String>,
    /// The query groups this note does not match (partial and `Any` hits).
    pub missing: Vec<String>,
}

/// One AND-group of the query and how many notes match it alone.
#[derive(Debug, Clone, PartialEq)]
pub struct Group {
    pub text: String,
    pub notes: usize,
    /// For a group that matches no note: other ways to write it that do,
    /// best first (a split word, a joined phrase, close spellings).
    pub suggestions: Vec<Suggestion>,
}

/// A search term to try instead, as it would be written in a query.
#[derive(Debug, Clone, PartialEq)]
pub struct Suggestion {
    pub text: String,
    pub notes: usize,
}

fn notes(n: usize) -> String {
    format!("{n} {}", if n == 1 { "note" } else { "notes" })
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct SearchResult {
    /// How the groups were combined.
    pub mode: Match,
    pub hits: Vec<Hit>,
    /// No note matches every group: `hits` are the closest notes, each listing
    /// what it misses.
    pub partial: bool,
    /// When no note matches every group: the groups, with their note counts.
    pub groups: Vec<Group>,
}

impl SearchResult {
    /// A plain-language account of an `All` search that matched nothing in
    /// full, for people and agents. None when every hit is a full match.
    pub fn explanation(&self) -> Option<String> {
        if self.groups.is_empty() {
            return None;
        }
        let counts = self
            .groups
            .iter()
            .map(|g| {
                let tries = g
                    .suggestions
                    .iter()
                    .map(|x| format!("{} ({})", x.text, notes(x.notes)))
                    .collect::<Vec<_>>();
                if tries.is_empty() {
                    format!("{} ({})", g.text, notes(g.notes))
                } else {
                    format!(
                        "{} ({}; try {})",
                        g.text,
                        notes(g.notes),
                        tries.join(" or ")
                    )
                }
            })
            .collect::<Vec<_>>();
        let n = self.groups.len();
        if self.mode == Match::Any {
            return Some(format!(
                "No note matches any word of the query: {}.",
                counts.join(", ")
            ));
        }
        let mut s = if n == 1 {
            format!("No note matches {}.", counts[0])
        } else {
            format!(
                "No note matches all {n} groups of the query: {}. Words joined by OR form one \
                 group, and every group must match.",
                counts.join(" AND ")
            )
        };
        if self.partial {
            s.push_str(" Showing the closest notes instead; each lists the groups it misses.");
        }
        if n > 1 {
            s.push_str(
                " To find notes with any of the words, search with match \"any\" (--any on the \
                 command line).",
            );
        }
        Some(s)
    }
}

/// Run a search. `restrict` is SQL selecting allowed paths (already rewritten).
pub fn search(
    conn: &Connection,
    query: &str,
    restrict: Option<&str>,
    limit: usize,
    mode: Match,
) -> Result<SearchResult, String> {
    let parsed = syntax::parse(query)?;
    let groups: Vec<Query> = parsed
        .must
        .iter()
        .map(|g| Query {
            must: vec![g.clone()],
            not: vec![],
        })
        .collect();
    let any = Query {
        not: parsed.not.clone(),
        ..syntax::any_positive(&parsed)
    };
    let s = Search { conn, restrict };
    let full = match mode {
        Match::All => s.rank(&syntax::to_fts5_boosted(&parsed), limit)?,
        Match::Any => s.rank(&syntax::to_fts5_boosted(&any), limit)?,
    };
    let mut result = SearchResult {
        mode,
        ..Default::default()
    };
    let docs = if !full.is_empty() {
        full
    } else {
        // Nothing matches (every group, or with `any` any word): say how many
        // notes match each group, suggest other ways to write groups that
        // match none, and offer the closest notes.
        let mut vocab = None;
        for g in &parsed.must {
            let q = Query {
                must: vec![g.clone()],
                not: parsed.not.clone(),
            };
            let n = s.count(&syntax::to_fts5(&q))?;
            let suggestions = if n == 0 {
                let v = match &mut vocab {
                    Some(v) => v,
                    None => vocab.insert(s.vocabulary()?),
                };
                s.suggest(g, &parsed.not, v)?
            } else {
                Vec::new()
            };
            result.groups.push(Group {
                text: syntax::group_text(g),
                notes: n,
                suggestions,
            });
        }
        if mode == Match::Any || parsed.must.len() < 2 {
            Vec::new()
        } else {
            // Ranked as `match: any` ranks: by BM25, so a rare word counts
            // for more than a common one, and a word in no note for nothing.
            // (Ranking by the number of groups matched let notes with only
            // common words outrank the relevant ones.)
            let pool = s.rank(&syntax::to_fts5_boosted(&any), limit)?;
            result.partial = !pool.is_empty();
            pool
        }
    };
    if docs.is_empty() {
        return Ok(result);
    }
    // Which groups each note misses (only meaningful with several groups).
    let ids: Vec<i64> = docs.iter().map(|d| d.id).collect();
    let mut missing: HashMap<i64, Vec<String>> = HashMap::new();
    if (result.partial || mode == Match::Any) && groups.len() > 1 {
        for (g, clauses) in groups.iter().zip(&parsed.must) {
            let have: HashSet<i64> = s.which(&syntax::to_fts5(g), &ids)?.into_iter().collect();
            for id in &ids {
                if !have.contains(id) {
                    missing
                        .entry(*id)
                        .or_default()
                        .push(syntax::group_text(clauses));
                }
            }
        }
    }
    let positive = syntax::any_positive(&parsed);
    let clauses: Vec<Clause> = positive.must[0].clone();
    let analyzer = Analyzer::new(LANGS);
    result.hits = s.locate(docs, &positive, &clauses, &analyzer, &mut missing)?;
    Ok(result)
}

struct Doc {
    id: i64,
    path: String,
    basename: String,
    body_line: i64,
    lines: i64,
    score: f64,
}

struct Search<'a> {
    conn: &'a Connection,
    restrict: Option<&'a str>,
}

fn e(e: rusqlite::Error) -> String {
    e.to_string()
}

impl Search<'_> {
    fn filter(&self) -> String {
        self.restrict
            .map(|r| format!("AND d.path IN ({r})"))
            .unwrap_or_default()
    }

    /// Documents matching an FTS5 expression, best first.
    fn rank(&self, fts: &str, limit: usize) -> Result<Vec<Doc>, String> {
        let sql = format!(
            "SELECT d.id, d.path, d.body_line, d.lines, bm25(docs_fts, 10.0, 3.0, 1.0) AS score, d.basename
             FROM docs_fts JOIN documents_t d ON d.id = docs_fts.rowid
             WHERE docs_fts MATCH ?1 {}
             ORDER BY score LIMIT ?2",
            self.filter()
        );
        let mut st = self.conn.prepare(&sql).map_err(e)?;
        st.query_map(params![fts, limit as i64], |r| {
            Ok(Doc {
                id: r.get(0)?,
                path: r.get(1)?,
                body_line: r.get(2)?,
                lines: r.get(3)?,
                score: r.get(4)?,
                basename: r.get(5)?,
            })
        })
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)
    }

    fn count(&self, fts: &str) -> Result<usize, String> {
        let sql = format!(
            "SELECT count(*) FROM docs_fts JOIN documents_t d ON d.id = docs_fts.rowid
             WHERE docs_fts MATCH ?1 {}",
            self.filter()
        );
        self.conn
            .query_row(&sql, [fts], |r| r.get::<_, i64>(0))
            .map(|n| n as usize)
            .map_err(e)
    }

    /// The index vocabulary: token -> notes. Tokens are folded words and
    /// their stems.
    fn vocabulary(&self) -> Result<HashMap<String, usize>, String> {
        let mut st = self
            .conn
            .prepare("SELECT term, doc FROM fts_vocab")
            .map_err(e)?;
        st.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)? as usize))
        })
        .map_err(e)?
        .collect::<Result<_, _>>()
        .map_err(e)
    }

    /// Other ways to write a group that matches no note, best first: a word
    /// split in two (`FullHD` -> `"Full HD"`) or a phrase joined (`"e mail"`
    /// -> `email`), which keep every letter; then close spellings (edit
    /// distance 1, or 2 for words of 8+ letters, as in spike 3), nearest and
    /// most used first. Each is counted within the filter (minus excluded
    /// words); only those that match notes are kept.
    fn suggest(
        &self,
        group: &[Clause],
        not: &[Clause],
        vocab: &HashMap<String, usize>,
    ) -> Result<Vec<Suggestion>, String> {
        const MAX: usize = 3;
        let mut cands: Vec<(Clause, String)> = Vec::new();
        for c in group {
            match c {
                Clause::Term(t) => {
                    let chars: Vec<usize> = t.char_indices().map(|(i, _)| i).collect();
                    if chars.len() <= 30 {
                        // Halves of at least two letters, both known words.
                        for &i in chars.iter().skip(2).take(chars.len().saturating_sub(3)) {
                            let (l, r) = t.split_at(i);
                            if vocab.contains_key(&analyzer::fold(l))
                                && vocab.contains_key(&analyzer::fold(r))
                            {
                                let p = Clause::Phrase(vec![l.to_string(), r.to_string()]);
                                cands.push((p, format!("\"{l} {r}\"")));
                            }
                        }
                    }
                    let folded = analyzer::fold(t);
                    let max = if folded.chars().count() >= 8 { 2 } else { 1 };
                    let mut close: Vec<(usize, std::cmp::Reverse<usize>, &str)> = vocab
                        .iter()
                        .filter(|(v, _)| **v != folded)
                        .filter_map(|(v, n)| {
                            analyzer::osa_distance(&folded, v, max)
                                .map(|d| (d, std::cmp::Reverse(*n), v.as_str()))
                        })
                        .collect();
                    close.sort();
                    for (_, _, v) in close.into_iter().take(MAX * 3) {
                        // A stem (`resolut`) is shown as a note writes it.
                        let word = self.as_written(v).unwrap_or_else(|| v.to_string());
                        cands.push((Clause::Term(word.clone()), word));
                    }
                }
                Clause::Phrase(ws) => {
                    let joined: String = ws.concat();
                    if vocab.contains_key(&analyzer::fold(&joined)) {
                        cands.push((Clause::Term(joined.clone()), joined));
                    }
                }
                Clause::Prefix(_) => {}
            }
        }
        let mut out: Vec<Suggestion> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for (clause, text) in cands {
            if out.len() == MAX {
                break;
            }
            if !seen.insert(analyzer::fold(&text)) {
                continue;
            }
            let q = Query {
                must: vec![vec![clause]],
                not: not.to_vec(),
            };
            let n = self.count(&syntax::to_fts5(&q))?;
            if n > 0 {
                out.push(Suggestion { text, notes: n });
            }
        }
        Ok(out)
    }

    /// A vocabulary token (folded word or stem) as a note writes it: the
    /// first highlighted word of a section containing it.
    fn as_written(&self, token: &str) -> Option<String> {
        let q = format!("\"{}\"", token.replace('"', "\"\""));
        let text: String = self
            .conn
            .query_row(
                "SELECT highlight(sections_fts, 0, char(1), char(2)) || ' ' ||
                        highlight(sections_fts, 1, char(1), char(2))
                 FROM sections_fts WHERE sections_fts MATCH ?1 LIMIT 1",
                [&q],
                |r| r.get(0),
            )
            .ok()?;
        let start = text.find('\u{1}')? + 1;
        let end = start + text[start..].find('\u{2}')?;
        Some(text[start..end].to_string())
    }

    /// Which of `ids` match an FTS5 expression.
    fn which(&self, fts: &str, ids: &[i64]) -> Result<Vec<i64>, String> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let list = ids.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mut st = self
            .conn
            .prepare(&format!(
                "SELECT rowid FROM docs_fts WHERE docs_fts MATCH ?1 AND rowid IN ({list})"
            ))
            .map_err(e)?;
        st.query_map([fts], |r| r.get(0))
            .map_err(e)?
            .collect::<Result<_, _>>()
            .map_err(e)
    }

    /// Hits for ranked documents: best section, snippet, where the query matched.
    fn locate(
        &self,
        docs: Vec<Doc>,
        positive: &Query,
        clauses: &[Clause],
        analyzer: &Analyzer,
        missing: &mut HashMap<i64, Vec<String>>,
    ) -> Result<Vec<Hit>, String> {
        let any = syntax::to_fts5(positive);
        let ids = docs
            .iter()
            .map(|d| d.id.to_string())
            .collect::<Vec<_>>()
            .join(",");
        let mut best: HashMap<i64, (i64, f64)> = HashMap::new();
        let mut st = self
            .conn
            .prepare(&format!(
                "SELECT s.id, s.doc_id, bm25(sections_fts, 5.0, 1.0)
                 FROM sections_fts JOIN sections_t s ON s.id = sections_fts.rowid
                 WHERE sections_fts MATCH ?1 AND s.doc_id IN ({ids})"
            ))
            .map_err(e)?;
        let rows = st
            .query_map([&any], |r| {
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
        let mut sec = self
            .conn
            .prepare(
                "SELECT s.heading, s.line_start, s.line_end, coalesce(snippet(sections_fts, 1, '[', ']', '…', 12), '')
                 FROM sections_fts JOIN sections_t s ON s.id = sections_fts.rowid
                 WHERE sections_fts MATCH ?1 AND sections_fts.rowid = ?2",
            )
            .map_err(e)?;
        // Text values only: scalars and list items (a list's own row is JSON).
        let mut props = self
            .conn
            .prepare(
                "SELECT key, value FROM property_rows
                 WHERE doc_id = ?1 AND kind = 'text' AND value IS NOT NULL ORDER BY rowid",
            )
            .map_err(e)?;
        let column = |col: &str, id: i64| -> Result<bool, String> {
            Ok(!self.which(&format!("{col} : ({any})"), &[id])?.is_empty())
        };
        let mut out = Vec::with_capacity(docs.len());
        for d in docs {
            let section = best.get(&d.id).and_then(|(sid, _)| {
                sec.query_row(params![any, sid], |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, String>(3)?,
                    ))
                })
                .ok()
            });
            let (heading, a, b, mut snippet) = section.unwrap_or_else(|| {
                (
                    String::new(),
                    d.body_line,
                    d.lines.max(d.body_line),
                    String::new(),
                )
            });
            let mut matched = Vec::new();
            let in_title = column("title", d.id)?;
            if in_title {
                matched.push("title".to_string());
            }
            // (key, matching values) in note order.
            let mut keys: Vec<(String, Vec<String>)> = Vec::new();
            if column("props", d.id)? {
                let rows: Vec<(String, String)> = props
                    .query_map([d.id], |r| Ok((r.get(0)?, r.get(1)?)))
                    .map_err(e)?
                    .collect::<Result<_, _>>()
                    .map_err(e)?;
                for (k, v) in rows {
                    if clauses.iter().any(|c| matches(analyzer, c, &v)) {
                        match keys.iter_mut().find(|(key, _)| *key == k) {
                            Some((_, vs)) => vs.push(v),
                            None => keys.push((k, vec![v])),
                        }
                    }
                }
                if keys.is_empty() {
                    // Matched inside a nested value.
                    matched.push("properties".to_string());
                }
                matched.extend(keys.iter().map(|(k, _)| format!("properties.{k}")));
            }
            if column("body", d.id)? {
                matched.push("text".to_string());
            }
            if snippet.is_empty() {
                if in_title {
                    snippet = highlight(analyzer, clauses, &d.basename);
                } else if !keys.is_empty() {
                    snippet = keys
                        .iter()
                        .map(|(k, vs)| {
                            let vs: Vec<String> = vs
                                .iter()
                                .map(|v| highlight(analyzer, clauses, &shorten(v)))
                                .collect();
                            format!("{k}: {}", vs.join(", "))
                        })
                        .collect::<Vec<_>>()
                        .join("; ");
                }
            }
            out.push(Hit {
                path: d.path,
                heading,
                line_start: a as usize,
                line_end: b as usize,
                snippet,
                score: -d.score,
                matched,
                missing: missing.remove(&d.id).unwrap_or_default(),
            });
        }
        Ok(out)
    }
}

/// Whether `text` contains `clause`, matched the way the `vaultdb` tokenizer
/// does: a word matches a term when they share a form (folded word or stem);
/// a prefix matches the start of a form; a phrase needs consecutive matches.
fn matches(a: &Analyzer, clause: &Clause, text: &str) -> bool {
    let words: Vec<Vec<String>> = analyzer::words(text).map(|(_, _, w)| a.forms(w)).collect();
    let term = |t: &str, w: &[String]| {
        let f = a.forms(t);
        w.iter().any(|x| f.contains(x))
    };
    match clause {
        Clause::Term(t) => words.iter().any(|w| term(t, w)),
        Clause::Prefix(p) => {
            let p = analyzer::fold(p);
            words.iter().any(|w| w.iter().any(|x| x.starts_with(&p)))
        }
        Clause::Phrase(ts) => {
            !ts.is_empty()
                && words
                    .windows(ts.len())
                    .any(|win| win.iter().zip(ts).all(|(w, t)| term(t, w)))
        }
    }
}

/// `text` with the words that match any clause in `[brackets]`.
fn highlight(a: &Analyzer, clauses: &[Clause], text: &str) -> String {
    let words: Vec<(usize, usize, &str)> = analyzer::words(text).collect();
    let forms: Vec<Vec<String>> = words.iter().map(|(_, _, w)| a.forms(w)).collect();
    let term = |t: &str, i: usize| {
        let f = a.forms(t);
        forms[i].iter().any(|x| f.contains(x))
    };
    let mut on = vec![false; words.len()];
    for c in clauses {
        match c {
            Clause::Term(t) => (0..words.len()).for_each(|i| on[i] |= term(t, i)),
            Clause::Prefix(p) => {
                let p = analyzer::fold(p);
                (0..words.len()).for_each(|i| on[i] |= forms[i].iter().any(|x| x.starts_with(&p)));
            }
            Clause::Phrase(ts) if !ts.is_empty() && ts.len() <= words.len() => {
                for i in 0..=words.len() - ts.len() {
                    if ts.iter().enumerate().all(|(j, t)| term(t, i + j)) {
                        (i..i + ts.len()).for_each(|k| on[k] = true);
                    }
                }
            }
            Clause::Phrase(_) => {}
        }
    }
    let mut out = String::with_capacity(text.len() + 8);
    let mut last = 0;
    for ((s, e, _), lit) in words.iter().zip(on) {
        if lit {
            out.push_str(&text[last..*s]);
            out.push('[');
            out.push_str(&text[*s..*e]);
            out.push(']');
            last = *e;
        }
    }
    out.push_str(&text[last..]);
    out
}

/// A long property value cut to about 120 characters.
fn shorten(v: &str) -> String {
    match v.char_indices().nth(120) {
        Some((i, _)) => format!("{}…", &v[..i]),
        None => v.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_matching_follows_the_tokenizer() {
        let a = Analyzer::new(LANGS);
        let t = |s: &str| Clause::Term(s.into());
        assert!(matches(&a, &t("bombillas"), "Cambiar la bombilla"));
        assert!(matches(&a, &t("resolucion"), "Resolución 1920x1080"));
        assert!(matches(&a, &t("4K"), "monitor 4k"));
        assert!(!matches(&a, &t("4K"), "monitor 1080p"));
        assert!(matches(&a, &Clause::Prefix("xran".into()), "uses xrandr"));
        let p = Clause::Phrase(vec!["video".into(), "mode".into()]);
        assert!(matches(&a, &p, "Force video modes"));
        assert!(!matches(&a, &p, "mode video"));
    }

    #[test]
    fn highlight_brackets_matching_words() {
        let a = Analyzer::new(LANGS);
        let t = |s: &str| Clause::Term(s.into());
        assert_eq!(
            highlight(&a, &[t("4K")], "Terminal font on 4K"),
            "Terminal font on [4K]"
        );
        assert_eq!(
            highlight(
                &a,
                &[t("bombillas"), Clause::Prefix("lam".into())],
                "Bombilla y lámpara"
            ),
            "[Bombilla] y [lámpara]"
        );
        let p = Clause::Phrase(vec!["video".into(), "mode".into()]);
        assert_eq!(
            highlight(&a, &[p], "video mode, not mode video"),
            "[video] [mode], not mode video"
        );
        assert_eq!(shorten(&"x".repeat(130)).chars().count(), 121);
    }

    #[test]
    fn explanation_names_groups_and_counts() {
        let group = |text: &str, notes: usize, suggestions: Vec<Suggestion>| Group {
            text: text.into(),
            notes,
            suggestions,
        };
        let r = SearchResult {
            mode: Match::All,
            hits: vec![],
            partial: true,
            groups: vec![
                group("4K", 4, vec![]),
                group("(resolución OR resolution)", 37, vec![]),
            ],
        };
        let s = r.explanation().unwrap();
        assert!(s.starts_with("No note matches all 2 groups of the query: 4K (4 notes) AND (resolución OR resolution) (37 notes)."), "{s}");
        assert!(
            s.contains("closest notes") && s.contains("match \"any\""),
            "{s}"
        );
        assert_eq!(SearchResult::default().explanation(), None);

        // Suggestions, and `any` with nothing at all.
        let tries = vec![
            Suggestion {
                text: "\"Full HD\"".into(),
                notes: 2,
            },
            Suggestion {
                text: "full".into(),
                notes: 1,
            },
        ];
        let r = SearchResult {
            mode: Match::Any,
            groups: vec![group("FullHD", 0, tries), group("zzq", 0, vec![])],
            ..Default::default()
        };
        assert_eq!(
            r.explanation().unwrap(),
            "No note matches any word of the query: FullHD (0 notes; try \"Full HD\" (2 notes) \
             or full (1 note)), zzq (0 notes)."
        );
    }
}
