//! fts-lab: full-text search experiments (spike 3).
//!
//!   fts-lab search <vault> <query> [--engine E] [--filter SQL] [--fuzzy] [--limit N]
//!   fts-lab eval   <vault> <queries.tsv> [--exclude PREFIX]...
//!   fts-lab bench  <vault> [--replicate N] [--dir DIR] [--exclude PREFIX]...
//!
//! Engines: plain, porter, vaultdb (all SQLite FTS5), tantivy.

mod analyzer;
mod corpus;
mod fts5;
mod query;
mod tantivy_backend;

use corpus::{Document, Section};
use fts5::{Fts5, Tok};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};
use tantivy_backend::Tantivy;

pub type R<T> = Result<T, Box<dyn std::error::Error>>;

#[derive(Debug, Clone)]
pub struct Hit {
    pub path: String,
    pub heading: String,
    pub line_start: usize,
    pub line_end: usize,
    pub snippet: String,
    pub score: f64,
}

const ENGINES: &[&str] = &["plain", "porter", "vaultdb", "tantivy"];

/// One engine, loaded, with what each search needs.
enum Engine {
    Fts5(Fts5, Vec<(String, i64)>),
    Tantivy(Box<Tantivy>, Fts5),
}

fn build(name: &str, sections: &[Section], docs: &[Document], dir: Option<&Path>) -> R<Engine> {
    let tok = match name {
        "plain" => Some(Tok::Plain),
        "porter" => Some(Tok::Porter),
        "vaultdb" => Some(Tok::Vaultdb),
        "tantivy" => None,
        _ => return Err(format!("unknown engine {name}").into()),
    };
    Ok(match tok {
        Some(t) => {
            let mut e = Fts5::open(dir.map(|d| d.join(format!("{name}.db"))).as_deref(), t)?;
            e.load(sections, docs)?;
            let vocab = e.vocabulary()?;
            Engine::Fts5(e, vocab)
        }
        None => {
            // Properties still live in SQLite; only text goes to Tantivy.
            let mut props = Fts5::open(None, Tok::Plain)?;
            props.load(&[], docs)?;
            let mut t = Tantivy::open(dir.map(|d| d.join("tantivy")).as_deref())?;
            t.load(sections, docs)?;
            Engine::Tantivy(Box::new(t), props)
        }
    })
}

/// Typo tolerance for FTS5: a term not in the index vocabulary is replaced by the
/// OR of vocabulary terms within edit distance 1 (2 for words of 8+ letters).
fn correct(
    q: &query::Query,
    vocab: &[(String, i64)],
    analyzer: &analyzer::Analyzer,
) -> query::Query {
    use query::Clause;
    let known: HashSet<&str> = vocab.iter().map(|(t, _)| t.as_str()).collect();
    let mut out = q.clone();
    for group in out.must.iter_mut() {
        let mut extra = Vec::new();
        for c in group.iter() {
            if let Clause::Term(t) = c {
                let folded = analyzer.forms(t).remove(0);
                if known.contains(folded.as_str()) {
                    continue;
                }
                let max = if folded.chars().count() >= 8 { 2 } else { 1 };
                let mut cands: Vec<(usize, i64, &str)> = vocab
                    .iter()
                    .filter_map(|(v, n)| {
                        analyzer::osa_distance(&folded, v, max).map(|d| (d, -*n, v.as_str()))
                    })
                    .collect();
                cands.sort();
                extra.extend(
                    cands
                        .into_iter()
                        .take(3)
                        .map(|(_, _, v)| Clause::Term(v.to_string())),
                );
            }
        }
        group.extend(extra);
    }
    out
}

fn search(e: &Engine, q: &str, filter: Option<&str>, fuzzy: bool, limit: usize) -> R<Vec<Hit>> {
    let parsed = query::parse(q)?;
    match e {
        Engine::Fts5(f, vocab) => {
            let parsed = if fuzzy {
                correct(&parsed, vocab, &analyzer::Analyzer::new(&[]))
            } else {
                parsed
            };
            let doc_query = if f.tok == Tok::Vaultdb {
                query::to_fts5_boosted(&parsed)
            } else {
                query::to_fts5(&parsed)
            };
            f.search(
                &doc_query,
                &query::to_fts5(&query::any_positive(&parsed)),
                filter,
                limit,
            )
        }
        Engine::Tantivy(t, props) => {
            let allowed: Option<Vec<String>> = match filter {
                Some(sql) => {
                    let mut st = props
                        .conn
                        .prepare_cached(&format!("SELECT path FROM documents d WHERE {sql}"))?;
                    Some(st.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?)
                }
                None => None,
            };
            t.search(&parsed, allowed.as_deref(), fuzzy, limit)
        }
    }
}

/// Distinct documents in rank order.
fn doc_ranking(hits: &[Hit]) -> Vec<String> {
    let mut seen = HashSet::new();
    hits.iter()
        .filter(|h| seen.insert(h.path.clone()))
        .map(|h| h.path.clone())
        .collect()
}

struct Args {
    pos: Vec<String>,
    engine: Option<String>,
    filter: Option<String>,
    fuzzy: bool,
    limit: usize,
    replicate: usize,
    dir: Option<PathBuf>,
    exclude: Vec<String>,
}

fn args() -> R<Args> {
    let mut a = Args {
        pos: vec![],
        engine: None,
        filter: None,
        fuzzy: false,
        limit: 10,
        replicate: 1,
        dir: None,
        exclude: vec![],
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{x} needs a value"));
        match x.as_str() {
            "--engine" => a.engine = Some(val()?),
            "--filter" => a.filter = Some(val()?),
            "--fuzzy" => a.fuzzy = true,
            "--limit" => a.limit = val()?.parse()?,
            "--replicate" => a.replicate = val()?.parse()?,
            "--dir" => a.dir = Some(val()?.into()),
            "--exclude" => a.exclude.push(val()?),
            _ => a.pos.push(x),
        }
    }
    Ok(a)
}

fn main() -> R<()> {
    let a = args()?;
    let cmd = a.pos.first().map(String::as_str).unwrap_or("");
    let vault = a
        .pos
        .get(1)
        .ok_or("usage: fts-lab search|eval|bench <vault> ...")?;
    let t0 = Instant::now();
    let (sections, docs) = corpus::read_vault(Path::new(vault), &a.exclude, a.replicate)?;
    eprintln!(
        "{} documents, {} sections, read in {:.2?}",
        docs.len(),
        sections.len(),
        t0.elapsed()
    );
    match cmd {
        "search" => {
            let q = a.pos.get(2).ok_or("search needs a query")?;
            let names: Vec<&str> = a
                .engine
                .as_deref()
                .map(|e| vec![e])
                .unwrap_or(ENGINES.to_vec());
            for name in names {
                let e = build(name, &sections, &docs, None)?;
                let t = Instant::now();
                let hits = search(&e, q, a.filter.as_deref(), a.fuzzy, a.limit)?;
                println!("== {name} ({} hits, {:.2?})", hits.len(), t.elapsed());
                for h in hits {
                    println!(
                        "  {:7.2}  {}:{}-{}  # {}",
                        h.score, h.path, h.line_start, h.line_end, h.heading
                    );
                    println!("           {}", h.snippet.replace('\n', " "));
                }
            }
        }
        "eval" => eval(&a, &sections, &docs)?,
        "bench" => bench(&a, &sections, &docs)?,
        _ => return Err(format!("unknown command {cmd:?}").into()),
    }
    Ok(())
}

/// queries.tsv: `category<TAB>query<TAB>expected path substrings (|-separated)[<TAB>filter SQL]`.
/// A query passes when every expected document is among the first 10 distinct documents.
/// `!` before an expectation means that document must NOT appear (precision checks).
fn eval(a: &Args, sections: &[Section], docs: &[Document]) -> R<()> {
    let file = a.pos.get(2).ok_or("eval needs a queries file")?;
    let text = std::fs::read_to_string(file)?;
    let rows: Vec<Vec<&str>> = text
        .lines()
        .filter(|l| !l.trim().is_empty() && !l.starts_with('#'))
        .map(|l| l.split('\t').collect())
        .collect();
    let engines: Vec<(&str, Engine)> = ENGINES
        .iter()
        .map(|n| Ok((*n, build(n, sections, docs, None)?)))
        .collect::<R<_>>()?;
    let mut totals = vec![0usize; engines.len()];
    println!(
        "{:<10} {:<34} {}",
        "category",
        "query",
        engines
            .iter()
            .map(|(n, _)| format!("{n:>8}"))
            .collect::<String>()
    );
    for row in &rows {
        let (cat, q, exp) = (row[0], row[1], row[2]);
        let filter = row.get(3).copied().filter(|f| !f.is_empty());
        let fuzzy = cat == "typo";
        let mut cells = String::new();
        for (i, (_, e)) in engines.iter().enumerate() {
            let cell = match search(e, q, filter, fuzzy, 50) {
                Ok(hits) => {
                    let ranking = doc_ranking(&hits);
                    let top: Vec<&String> = ranking.iter().take(10).collect();
                    let mut ok = true;
                    let mut ranks = Vec::new();
                    for x in exp.split('|') {
                        if let Some(neg) = x.strip_prefix('!') {
                            if top.iter().any(|p| p.contains(neg)) {
                                ok = false;
                                ranks.push("!".to_string());
                            }
                        } else {
                            match top.iter().position(|p| p.contains(x)) {
                                Some(r) => ranks.push((r + 1).to_string()),
                                None => {
                                    ok = false;
                                    ranks.push("-".into());
                                }
                            }
                        }
                    }
                    if ok {
                        totals[i] += 1;
                    }
                    format!("{} {}", if ok { "✓" } else { "✗" }, ranks.join(","))
                }
                Err(err) => format!(
                    "err:{}",
                    err.to_string().chars().take(4).collect::<String>()
                ),
            };
            cells.push_str(&format!("{cell:>8}"));
        }
        let label: String = q.chars().take(34).collect();
        println!("{cat:<10} {label:<34} {cells}");
    }
    println!(
        "{:<45}{}",
        "passed",
        totals
            .iter()
            .map(|t| format!("{:>8}", format!("{t}/{}", rows.len())))
            .collect::<String>()
    );
    Ok(())
}

fn median(mut v: Vec<Duration>) -> Duration {
    v.sort();
    v[v.len() / 2]
}

fn dir_size(p: &Path) -> u64 {
    let mut total = 0;
    if let Ok(rd) = std::fs::read_dir(p) {
        for e in rd.flatten() {
            let m = e.metadata().unwrap();
            total += if m.is_dir() {
                dir_size(&e.path())
            } else {
                m.len()
            };
        }
    }
    total
}

fn bench(a: &Args, sections: &[Section], docs: &[Document]) -> R<()> {
    let dir = a
        .dir
        .clone()
        .unwrap_or_else(|| std::env::temp_dir().join("fts-lab-bench"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir)?;
    let text_mb = sections
        .iter()
        .map(|s| s.body.len() + s.heading.len())
        .sum::<usize>() as f64
        / 1e6;
    println!(
        "corpus: {} docs, {} sections, {text_mb:.1} MB of text\n",
        docs.len(),
        sections.len()
    );
    let queries = [
        "software",
        "\"gauge symmetry\"",
        "language model training",
        "prometaphys*",
        "humor OR satire -politics",
    ];
    let names: Vec<&str> = a
        .engine
        .as_deref()
        .map(|e| vec![e])
        .unwrap_or(ENGINES.to_vec());
    // A document to rewrite repeatedly: pick one with several sections.
    let target = docs
        .iter()
        .find(|d| sections.iter().filter(|s| s.path == d.path).count() >= 5)
        .unwrap_or(&docs[0]);
    let target_secs: Vec<Section> = sections
        .iter()
        .filter(|s| s.path == target.path)
        .cloned()
        .collect();
    println!(
        "{:<8} {:>9} {:>9} {:>11} {:>11} {:>11}  query p50 ({})",
        "engine",
        "build",
        "size MB",
        "update p50",
        "update p95",
        "filter q",
        queries.len()
    );
    for name in names {
        let t = Instant::now();
        let mut e = build(name, sections, docs, Some(&dir))?;
        let build_t = t.elapsed();
        if let Engine::Fts5(f, _) = &e {
            f.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")?;
        }
        let size = match name {
            "tantivy" => dir_size(&dir.join("tantivy")),
            _ => std::fs::metadata(dir.join(format!("{name}.db")))?.len(),
        } as f64
            / 1e6;
        let mut qt = Vec::new();
        for q in queries {
            let v: Vec<Duration> = (0..21)
                .map(|_| {
                    let t = Instant::now();
                    search(&e, q, None, false, 10).unwrap();
                    t.elapsed()
                })
                .collect();
            qt.push(median(v));
        }
        let filter = "contains(json_extract(d.props, '$.topics'), 'Humor')";
        let fq = median(
            (0..21)
                .map(|_| {
                    let t = Instant::now();
                    search(&e, "language", Some(filter), false, 10).unwrap();
                    t.elapsed()
                })
                .collect(),
        );
        let mut ut = Vec::new();
        for i in 0..50 {
            let mut secs = target_secs.clone();
            secs[0].body.push_str(&format!("edit {i}\n"));
            let t = Instant::now();
            match &mut e {
                Engine::Fts5(f, _) => f.update_doc(target, &secs)?,
                Engine::Tantivy(tv, props) => {
                    // Two stores: SQLite for properties, Tantivy for text. Not atomic together.
                    props.update_doc(target, &[])?;
                    tv.update_doc(target, &secs)?
                }
            }
            ut.push(t.elapsed());
        }
        ut.sort();
        let p95 = ut[ut.len() * 95 / 100];
        println!(
            "{name:<8} {:>9.2?} {size:>9.1} {:>11.2?} {p95:>11.2?} {fq:>11.2?}  {}",
            build_t,
            median(ut.clone()),
            qt.iter()
                .map(|d| format!("{d:.2?}"))
                .collect::<Vec<_>>()
                .join("  ")
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Vec<Section>, Vec<Document>) {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/search-vault");
        corpus::read_vault(&root, &[], 1).unwrap()
    }

    /// Updating a document replaces its text: old words vanish, new ones are found,
    /// with the new line range.
    #[test]
    fn update_replaces_text_in_every_engine() {
        let (sections, docs) = fixture();
        let doc = docs.iter().find(|d| d.path.ends_with("Inbox.md")).unwrap();
        let content = "---\ntopics: [Humor]\n---\n# Inbox\n\nThe zeppelin landed.\n";
        let new_doc = corpus::document(doc.id, doc.path.clone(), content);
        let new_secs = corpus::sections_of(&doc.path, content, 1000);
        for name in ENGINES {
            let mut e = build(name, &sections, &docs, None).unwrap();
            assert_eq!(
                search(&e, "nino", None, false, 10).unwrap().len(),
                1,
                "{name}"
            );
            match &mut e {
                Engine::Fts5(f, _) => f.update_doc(&new_doc, &new_secs).unwrap(),
                Engine::Tantivy(t, props) => {
                    props.update_doc(&new_doc, &[]).unwrap();
                    t.update_doc(&new_doc, &new_secs).unwrap()
                }
            }
            assert!(
                search(&e, "nino", None, false, 10).unwrap().is_empty(),
                "{name}: old text still found"
            );
            let hits = search(&e, "zeppelin", None, false, 10).unwrap();
            assert_eq!(hits.len(), 1, "{name}");
            assert_eq!((hits[0].line_start, hits[0].line_end), (4, 6), "{name}");
            assert!(
                hits[0].snippet.contains("[zeppelin]"),
                "{name}: {}",
                hits[0].snippet
            );
            // The property filter sees the new properties.
            let f = "contains(json_extract(d.props, '$.topics'), 'Humor')";
            assert_eq!(
                search(&e, "zeppelin", Some(f), false, 10).unwrap().len(),
                1,
                "{name}"
            );
        }
    }

    #[test]
    fn custom_tokenizer_folds_and_stems_both_languages() {
        let (sections, docs) = fixture();
        let e = build("vaultdb", &sections, &docs, None).unwrap();
        for q in [
            "Contratación",
            "contratacion",
            "licitaciones",
            "bombillas",
            "dreams",
            "quantizing",
        ] {
            assert!(!search(&e, q, None, false, 10).unwrap().is_empty(), "{q}");
        }
        // Prefix queries use the unstemmed form.
        assert!(!search(&e, "cosmolog*", None, false, 10).unwrap().is_empty());
    }
}
