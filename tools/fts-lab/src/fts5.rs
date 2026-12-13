//! SQLite FTS5 backend, with an optional custom tokenizer written in Rust.

use crate::analyzer::{Analyzer, words};
use crate::corpus::{Document, Section};
use crate::{Hit, R};
use rusqlite::ffi;
use rusqlite::functions::FunctionFlags;
use rusqlite::{Connection, params};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::path::Path;

/// Which FTS5 tokenizer to use.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Tok {
    /// Built-in: words, lowercase, diacritics removed. No stemming.
    Plain,
    /// Built-in Porter stemmer (English only) over `unicode61`.
    Porter,
    /// Custom Rust tokenizer: folded word + English and Spanish stems, colocated.
    Vaultdb,
}

impl Tok {
    fn spec(self) -> &'static str {
        match self {
            Tok::Plain => "unicode61 remove_diacritics 2",
            Tok::Porter => "porter unicode61 remove_diacritics 2",
            Tok::Vaultdb => "vaultdb en es",
        }
    }
}

pub struct Fts5 {
    pub conn: Connection,
    pub tok: Tok,
}

// --- Custom tokenizer through the FTS5 C API ---------------------------------

/// Tokenizer instance handed to FTS5 (as `Fts5Tokenizer*`). Each word's forms
/// are cached: a vault's vocabulary is far smaller than its token count.
struct TokInstance {
    analyzer: Analyzer,
    cache: std::cell::RefCell<std::collections::HashMap<String, Vec<String>>>,
}

unsafe extern "C" fn tok_create(
    _ud: *mut c_void,
    az_arg: *mut *const c_char,
    n_arg: c_int,
    pp_out: *mut *mut ffi::Fts5Tokenizer,
) -> c_int {
    let mut langs = Vec::new();
    for i in 0..n_arg as usize {
        // SAFETY: FTS5 passes `n_arg` valid NUL-terminated strings.
        let s = unsafe { CStr::from_ptr(*az_arg.add(i)) }
            .to_string_lossy()
            .into_owned();
        langs.push(s);
    }
    let refs: Vec<&str> = langs.iter().map(String::as_str).collect();
    let inst = Box::new(TokInstance {
        analyzer: Analyzer::new(&refs),
        cache: Default::default(),
    });
    // SAFETY: pp_out is a valid out-pointer provided by FTS5.
    unsafe { *pp_out = Box::into_raw(inst) as *mut ffi::Fts5Tokenizer };
    ffi::SQLITE_OK
}

unsafe extern "C" fn tok_delete(p: *mut ffi::Fts5Tokenizer) {
    // SAFETY: created by `tok_create` with Box::into_raw.
    drop(unsafe { Box::from_raw(p as *mut TokInstance) });
}

type XToken = unsafe extern "C" fn(*mut c_void, c_int, *const c_char, c_int, c_int, c_int) -> c_int;

unsafe extern "C" fn tok_tokenize(
    p: *mut ffi::Fts5Tokenizer,
    ctx: *mut c_void,
    flags: c_int,
    text: *const c_char,
    n_text: c_int,
    x_token: Option<XToken>,
) -> c_int {
    let Some(x_token) = x_token else {
        return ffi::SQLITE_ERROR;
    };
    // SAFETY: `p` is our TokInstance; `text` points to `n_text` bytes for this call.
    let inst = unsafe { &*(p as *const TokInstance) };
    let bytes = unsafe { std::slice::from_raw_parts(text as *const u8, n_text.max(0) as usize) };
    let text = String::from_utf8_lossy(bytes);
    // Only the folded (unstemmed) form for prefix queries (`curat*`) and for
    // exact-form query strings marked with a leading `=` (used to rank literal
    // matches above stem-only matches).
    let exact = flags & ffi::FTS5_TOKENIZE_PREFIX != 0
        || (flags & ffi::FTS5_TOKENIZE_QUERY != 0 && text.trim_start().starts_with('='));
    let mut cache = inst.cache.borrow_mut();
    if cache.len() > 1_000_000 {
        cache.clear();
    }
    for (start, end, word) in words(&text) {
        if !cache.contains_key(word) {
            cache.insert(word.to_string(), inst.analyzer.forms(word));
        }
        let forms = &cache[word];
        let n = if exact { 1 } else { forms.len() };
        for (i, f) in forms.iter().take(n).enumerate() {
            let tflags = if i == 0 { 0 } else { ffi::FTS5_TOKEN_COLOCATED };
            // SAFETY: FTS5 copies the token before returning.
            let rc = unsafe {
                x_token(
                    ctx,
                    tflags,
                    f.as_ptr() as *const c_char,
                    f.len() as c_int,
                    start as c_int,
                    end as c_int,
                )
            };
            if rc != ffi::SQLITE_OK {
                return rc;
            }
        }
    }
    ffi::SQLITE_OK
}

fn register_tokenizer(conn: &Connection) -> R<()> {
    // SAFETY: standard FTS5 API retrieval (`SELECT fts5(?1)` with a bound pointer),
    // then registration of static callbacks. The tokenizer struct is copied by FTS5.
    unsafe {
        let db = conn.handle();
        let mut api: *mut ffi::fts5_api = std::ptr::null_mut();
        let mut stmt: *mut ffi::sqlite3_stmt = std::ptr::null_mut();
        let sql = c"SELECT fts5(?1)";
        if ffi::sqlite3_prepare_v2(db, sql.as_ptr(), -1, &mut stmt, std::ptr::null_mut())
            != ffi::SQLITE_OK
        {
            return Err("cannot prepare fts5() lookup".into());
        }
        ffi::sqlite3_bind_pointer(
            stmt,
            1,
            &mut api as *mut *mut ffi::fts5_api as *mut c_void,
            c"fts5_api_ptr".as_ptr(),
            None,
        );
        ffi::sqlite3_step(stmt);
        ffi::sqlite3_finalize(stmt);
        if api.is_null() {
            return Err("FTS5 API not available".into());
        }
        let mut t = ffi::fts5_tokenizer {
            xCreate: Some(tok_create),
            xDelete: Some(tok_delete),
            xTokenize: Some(tok_tokenize),
        };
        let create = (*api).xCreateTokenizer.ok_or("no xCreateTokenizer")?;
        let rc = create(api, c"vaultdb".as_ptr(), std::ptr::null_mut(), &mut t, None);
        if rc != ffi::SQLITE_OK {
            return Err(format!("xCreateTokenizer failed: {rc}").into());
        }
    }
    Ok(())
}

// --- Backend ------------------------------------------------------------------

impl Fts5 {
    pub fn open(path: Option<&Path>, tok: Tok) -> R<Self> {
        let conn = match path {
            Some(p) => Connection::open(p)?,
            None => Connection::open_in_memory()?,
        };
        conn.execute_batch(
            "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA cache_size=-65536;",
        )?;
        register_tokenizer(&conn)?;
        conn.create_scalar_function(
            "contains",
            2,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |ctx| {
                let list: Option<String> = ctx.get(0)?;
                let item: Option<String> = ctx.get(1)?;
                Ok(match (list, item) {
                    (Some(l), Some(i)) => match serde_json::from_str::<serde_json::Value>(&l) {
                        Ok(serde_json::Value::Array(a)) => a.iter().any(|v| v.as_str() == Some(&i)),
                        Ok(serde_json::Value::String(s)) => s == i,
                        _ => false,
                    },
                    _ => false,
                })
            },
        )?;
        conn.execute_batch(&format!(
            "CREATE TABLE documents (id INTEGER PRIMARY KEY, path TEXT UNIQUE, props TEXT,
                                     body_line INT, lines INT);
             CREATE TABLE sections (id INTEGER PRIMARY KEY, doc_id INT, heading TEXT, level INT,
                                    line_start INT, line_end INT);
             CREATE INDEX sections_doc ON sections(doc_id);
             -- Document rows rank only (snippets come from sections), so their text is
             -- not stored: the vault file is the content.
             CREATE VIRTUAL TABLE docs_fts USING fts5(title, props, body, tokenize = '{t}',
                                                  content = '', contentless_delete = 1);
             CREATE VIRTUAL TABLE sections_fts USING fts5(heading, body, tokenize = '{t}'{sec_opts});
             CREATE VIRTUAL TABLE fts_vocab USING fts5vocab(docs_fts, row);",
            t = tok.spec(),
            // Experiment: FTS_CONTENTLESS_SECTIONS=1 stores no text at all (no snippets).
            sec_opts = if std::env::var_os("FTS_CONTENTLESS_SECTIONS").is_some() {
                ", content = '', contentless_delete = 1"
            } else {
                ""
            }
        ))?;
        Ok(Fts5 { conn, tok })
    }

    fn insert_doc(tx: &Connection, d: &Document) -> R<()> {
        tx.prepare_cached("INSERT INTO documents VALUES (?1, ?2, ?3, ?4, ?5)")?
            .execute(params![
                d.id,
                d.path,
                d.props,
                d.body_line as i64,
                d.lines as i64
            ])?;
        tx.prepare_cached(
            "INSERT INTO docs_fts (rowid, title, props, body) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![d.id, d.title, d.props_text, d.body])?;
        Ok(())
    }

    fn insert_section(tx: &Connection, doc_id: i64, s: &Section) -> R<()> {
        tx.prepare_cached("INSERT INTO sections VALUES (?1, ?2, ?3, ?4, ?5, ?6)")?
            .execute(params![
                s.id,
                doc_id,
                s.heading,
                s.level,
                s.line_start as i64,
                s.line_end as i64
            ])?;
        tx.prepare_cached("INSERT INTO sections_fts (rowid, heading, body) VALUES (?1, ?2, ?3)")?
            .execute(params![s.id, s.heading, s.body])?;
        Ok(())
    }

    /// `sections` must be grouped by document, in the order of `docs`.
    pub fn load(&mut self, sections: &[Section], docs: &[Document]) -> R<()> {
        let tx = self.conn.transaction()?;
        let ids: std::collections::HashMap<&str, i64> =
            docs.iter().map(|d| (d.path.as_str(), d.id)).collect();
        for d in docs {
            Self::insert_doc(&tx, d)?;
        }
        for s in sections {
            Self::insert_section(&tx, ids[s.path.as_str()], s)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Replace one document (properties, text, sections) in a single transaction.
    pub fn update_doc(&mut self, doc: &Document, sections: &[Section]) -> R<()> {
        let tx = self.conn.transaction()?;
        tx.execute(
            "DELETE FROM sections_fts WHERE rowid IN (SELECT id FROM sections WHERE doc_id = ?1)",
            [doc.id],
        )?;
        tx.execute("DELETE FROM sections WHERE doc_id = ?1", [doc.id])?;
        tx.execute("DELETE FROM docs_fts WHERE rowid = ?1", [doc.id])?;
        tx.execute("DELETE FROM documents WHERE id = ?1", [doc.id])?;
        Self::insert_doc(&tx, doc)?;
        let base: i64 = tx.query_row("SELECT coalesce(max(id), 0) + 1 FROM sections", [], |r| {
            r.get(0)
        })?;
        for (i, s) in sections.iter().enumerate() {
            let mut s = s.clone();
            s.id = base + i as i64;
            Self::insert_section(&tx, doc.id, &s)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Rank whole documents with `doc_query` (optionally combined with a SQL
    /// condition over `d`, the documents table), then locate the best section of
    /// each with `section_query` (the positive terms OR-ed).
    pub fn search(
        &self,
        doc_query: &str,
        section_query: &str,
        filter: Option<&str>,
        limit: usize,
    ) -> R<Vec<Hit>> {
        let sql = format!(
            "SELECT d.id, d.path, d.body_line, d.lines, bm25(docs_fts, 10.0, 3.0, 1.0) AS score
             FROM docs_fts JOIN documents d ON d.id = docs_fts.rowid
             WHERE docs_fts MATCH ?1 {}
             ORDER BY score LIMIT ?2",
            filter.map(|f| format!("AND ({f})")).unwrap_or_default()
        );
        let mut st = self.conn.prepare_cached(&sql)?;
        let docs: Vec<(i64, String, i64, i64, f64)> = st
            .query_map(params![doc_query, limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?))
            })?
            .collect::<Result<_, _>>()?;
        // Best section of every top document in one pass over the posting lists,
        // then one snippet per chosen section.
        let mut best: std::collections::HashMap<i64, (i64, f64)> = Default::default();
        if !docs.is_empty() {
            let ids = docs
                .iter()
                .map(|d| d.0.to_string())
                .collect::<Vec<_>>()
                .join(",");
            let mut st = self.conn.prepare(&format!(
                "SELECT s.id, s.doc_id, bm25(sections_fts, 5.0, 1.0)
                 FROM sections_fts JOIN sections s ON s.id = sections_fts.rowid
                 WHERE sections_fts MATCH ?1 AND s.doc_id IN ({ids})"
            ))?;
            let rows = st.query_map([section_query], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, i64>(1)?,
                    r.get::<_, f64>(2)?,
                ))
            })?;
            for row in rows {
                let (sid, did, score) = row?;
                let e = best.entry(did).or_insert((sid, score));
                if score < e.1 {
                    *e = (sid, score);
                }
            }
        }
        let mut sec = self.conn.prepare_cached(
            "SELECT s.heading, s.line_start, s.line_end, coalesce(snippet(sections_fts, 1, '[', ']', '…', 12), '')
             FROM sections_fts JOIN sections s ON s.id = sections_fts.rowid
             WHERE sections_fts MATCH ?1 AND sections_fts.rowid = ?2",
        )?;
        let mut out = Vec::new();
        for (id, path, body_line, lines, score) in docs {
            let found = match best.get(&id) {
                Some((sid, _)) => sec
                    .query_row(params![section_query, sid], |r| {
                        Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
                    })
                    .ok(),
                None => None,
            };
            // No section matches when only the title or properties do.
            let (heading, a, b, snippet): (String, i64, i64, String) =
                found.unwrap_or_else(|| (String::new(), body_line, lines, String::new()));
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

    /// All indexed terms (for typo correction).
    pub fn vocabulary(&self) -> R<Vec<(String, i64)>> {
        let mut st = self.conn.prepare("SELECT term, doc FROM fts_vocab")?;
        let v = st
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<_, _>>()?;
        Ok(v)
    }
}
