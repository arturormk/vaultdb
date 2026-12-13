//! Tantivy backend: a separate index next to SQLite.
//!
//! One index holds two kinds of rows: whole documents (for ranking) and sections
//! (for locating hits). Tantivy gives one analyzer per field, so every text field
//! is indexed twice, with the English and with the Spanish stemmer. Property
//! filters run in SQLite (which owns properties) and become a set of allowed paths.

use crate::analyzer::fold;
use crate::corpus::{Document, Section};
use crate::query::{self, Clause};
use crate::{Hit, R};
use std::path::Path;
use tantivy::collector::TopDocs;
use tantivy::query::{
    BooleanQuery, BoostQuery, Occur, Query, QueryParser, RegexQuery, TermQuery, TermSetQuery,
};
use tantivy::schema::{
    FAST, Field, INDEXED, IndexRecordOption, STORED, STRING, Schema, TextFieldIndexing,
    TextOptions, Value,
};
use tantivy::snippet::SnippetGenerator;
use tantivy::tokenizer::{
    AsciiFoldingFilter, Language, LowerCaser, RemoveLongFilter, SimpleTokenizer, Stemmer,
    TextAnalyzer,
};
use tantivy::{Index, IndexReader, IndexWriter, ReloadPolicy, TantivyDocument, Term, doc};

pub struct Tantivy {
    pub index: Index,
    reader: IndexReader,
    writer: IndexWriter,
    f: Fields,
}

#[derive(Clone, Copy)]
struct Fields {
    kind: Field,
    path: Field,
    title_en: Field,
    title_es: Field,
    props_en: Field,
    props_es: Field,
    body_en: Field,
    body_doc: Field,
    body_es: Field,
    line_start: Field,
    line_end: Field,
}

impl Fields {
    /// (field, boost) for every searchable text field.
    fn text(&self) -> [(Field, f32); 7] {
        [
            (self.title_en, 10.0),
            (self.title_es, 10.0),
            (self.props_en, 3.0),
            (self.props_es, 3.0),
            (self.body_en, 1.0),
            (self.body_doc, 1.0),
            (self.body_es, 1.0),
        ]
    }
}

fn analyzer(lang: Language) -> TextAnalyzer {
    TextAnalyzer::builder(SimpleTokenizer::default())
        .filter(RemoveLongFilter::limit(60))
        .filter(LowerCaser)
        .filter(Stemmer::new(lang))
        .filter(AsciiFoldingFilter)
        .build()
}

impl Tantivy {
    /// `dir`: on-disk index directory (recreated), or `None` for RAM.
    pub fn open(dir: Option<&Path>) -> R<Self> {
        let mut sb = Schema::builder();
        let text = |tok: &str, stored: bool| {
            let o = TextOptions::default().set_indexing_options(
                TextFieldIndexing::default()
                    .set_tokenizer(tok)
                    .set_index_option(IndexRecordOption::WithFreqsAndPositions),
            );
            if stored { o.set_stored() } else { o }
        };
        let f = Fields {
            kind: sb.add_text_field("kind", STRING),
            path: sb.add_text_field("path", STRING | STORED),
            title_en: sb.add_text_field("title_en", text("en", true)),
            title_es: sb.add_text_field("title_es", text("es", false)),
            props_en: sb.add_text_field("props_en", text("en", false)),
            props_es: sb.add_text_field("props_es", text("es", false)),
            // Stored, for section snippets. Document bodies go to body_doc (not stored).
            body_en: sb.add_text_field("body_en", text("en", true)),
            body_doc: sb.add_text_field("body_doc", text("en", false)),
            body_es: sb.add_text_field("body_es", text("es", false)),
            line_start: sb.add_u64_field("line_start", STORED | INDEXED | FAST),
            line_end: sb.add_u64_field("line_end", STORED),
        };
        let schema = sb.build();
        let index = match dir {
            Some(d) => {
                let _ = std::fs::remove_dir_all(d);
                std::fs::create_dir_all(d)?;
                Index::create_in_dir(d, schema)?
            }
            None => Index::create_in_ram(schema),
        };
        index
            .tokenizers()
            .register("en", analyzer(Language::English));
        index
            .tokenizers()
            .register("es", analyzer(Language::Spanish));
        // Bulk loads want a large multi-threaded writer; single-document updates
        // want a small one (commit cost grows with threads and arena size).
        let (threads, heap) = match std::env::var("FTS_TANTIVY_WRITER").as_deref() {
            Ok("small") => (1, 15_000_000),
            _ => (4, 200_000_000),
        };
        let writer = index.writer_with_num_threads(threads, heap)?;
        let reader = index
            .reader_builder()
            .reload_policy(ReloadPolicy::Manual)
            .try_into()?;
        Ok(Tantivy {
            index,
            reader,
            writer,
            f,
        })
    }

    fn add_doc(&self, d: &Document) -> R<()> {
        let f = self.f;
        // The body is indexed but not stored: the vault file is the content.
        let td = doc!(
            f.kind => "doc",
            f.path => d.path.clone(),
            f.title_en => d.title.clone(),
            f.title_es => d.title.clone(),
            f.props_en => d.props_text.clone(),
            f.props_es => d.props_text.clone(),
            f.body_doc => d.body.clone(),
            f.body_es => d.body.clone(),
            f.line_start => d.body_line as u64,
            f.line_end => d.lines as u64,
        );
        self.writer.add_document(td)?;
        Ok(())
    }

    fn add_section(&self, s: &Section) -> R<()> {
        let f = self.f;
        self.writer.add_document(doc!(
            f.kind => "section",
            f.path => s.path.clone(),
            f.title_en => s.heading.clone(),
            f.title_es => s.heading.clone(),
            f.body_en => s.body.clone(),
            f.body_es => s.body.clone(),
            f.line_start => s.line_start as u64,
            f.line_end => s.line_end as u64,
        ))?;
        Ok(())
    }

    pub fn load(&mut self, sections: &[Section], docs: &[Document]) -> R<()> {
        for d in docs {
            self.add_doc(d)?;
        }
        for s in sections {
            self.add_section(s)?;
        }
        self.writer.commit()?;
        self.reader.reload()?;
        Ok(())
    }

    /// Replace one document and its sections, then commit (what a file change needs).
    pub fn update_doc(&mut self, doc: &Document, sections: &[Section]) -> R<()> {
        self.writer
            .delete_term(Term::from_field_text(self.f.path, &doc.path));
        self.add_doc(doc)?;
        for s in sections {
            self.add_section(s)?;
        }
        self.writer.commit()?;
        self.reader.reload()?;
        Ok(())
    }

    fn clause(&self, parser: &QueryParser, c: &Clause) -> R<Box<dyn Query>> {
        Ok(match c {
            Clause::Term(t) => parser.parse_query(&format!("\"{t}\""))?,
            Clause::Phrase(w) => parser.parse_query(&format!("\"{}\"", w.join(" ")))?,
            // Prefixes match unstemmed, folded text against the (stemmed) terms.
            Clause::Prefix(p) => {
                let pattern = format!("{}.*", fold(p));
                let mut parts: Vec<(Occur, Box<dyn Query>)> = Vec::new();
                for (field, boost) in self.f.text() {
                    let q = RegexQuery::from_pattern(&pattern, field)?;
                    parts.push((Occur::Should, Box::new(BoostQuery::new(Box::new(q), boost))));
                }
                Box::new(BooleanQuery::new(parts))
            }
        })
    }

    fn build(&self, q: &query::Query, kind: &str, fuzzy: bool) -> R<Box<dyn Query>> {
        let mut parser =
            QueryParser::for_index(&self.index, self.f.text().iter().map(|(f, _)| *f).collect());
        for (field, boost) in self.f.text() {
            parser.set_field_boost(field, boost);
            if fuzzy {
                parser.set_field_fuzzy(field, false, 1, true);
            }
        }
        let mut parts: Vec<(Occur, Box<dyn Query>)> = vec![(
            Occur::Must,
            Box::new(TermQuery::new(
                Term::from_field_text(self.f.kind, kind),
                IndexRecordOption::Basic,
            )),
        )];
        for group in &q.must {
            let ors = group
                .iter()
                .map(|c| Ok((Occur::Should, self.clause(&parser, c)?)))
                .collect::<R<Vec<_>>>()?;
            parts.push((Occur::Must, Box::new(BooleanQuery::new(ors))));
        }
        for c in &q.not {
            parts.push((Occur::MustNot, self.clause(&parser, c)?));
        }
        Ok(Box::new(BooleanQuery::new(parts)))
    }

    /// `allowed`: restrict to these paths (from a property filter run in SQLite).
    pub fn search(
        &self,
        q: &query::Query,
        allowed: Option<&[String]>,
        fuzzy: bool,
        limit: usize,
    ) -> R<Vec<Hit>> {
        let f = self.f;
        let mut dq = self.build(q, "doc", fuzzy)?;
        if let Some(paths) = allowed {
            let set = TermSetQuery::new(paths.iter().map(|p| Term::from_field_text(f.path, p)));
            dq = Box::new(BooleanQuery::new(vec![
                (Occur::Must, dq),
                (Occur::Must, Box::new(set)),
            ]));
        }
        let searcher = self.reader.searcher();
        let top = searcher.search(&dq, &TopDocs::with_limit(limit).order_by_score())?;
        let sq = self.build(&query::any_positive(q), "section", fuzzy)?;
        let mut sg = SnippetGenerator::create(&searcher, &*sq, f.body_en)?;
        sg.set_max_num_chars(120);
        let mut out = Vec::new();
        for (score, addr) in top {
            let d: TantivyDocument = searcher.doc(addr)?;
            let text = |d: &TantivyDocument, field| {
                d.get_first(field)
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string()
            };
            let num = |d: &TantivyDocument, field| {
                d.get_first(field).and_then(|v| v.as_u64()).unwrap_or(0) as usize
            };
            let path = text(&d, f.path);
            let in_doc = BooleanQuery::new(vec![
                (Occur::Must, sq.box_clone()),
                (
                    Occur::Must,
                    Box::new(TermQuery::new(
                        Term::from_field_text(f.path, &path),
                        IndexRecordOption::Basic,
                    )),
                ),
            ]);
            let mut hit = Hit {
                path: path.clone(),
                heading: String::new(),
                line_start: num(&d, f.line_start),
                line_end: num(&d, f.line_end),
                snippet: String::new(),
                score: score as f64,
            };
            if let Some((_, saddr)) = searcher
                .search(&in_doc, &TopDocs::with_limit(1).order_by_score())?
                .first()
            {
                let s: TantivyDocument = searcher.doc(*saddr)?;
                let sn = sg.snippet_from_doc(&s);
                let frag = sn.fragment();
                let mut snippet = String::new();
                let mut last = 0;
                for r in sn.highlighted() {
                    snippet.push_str(&frag[last..r.start]);
                    snippet.push('[');
                    snippet.push_str(&frag[r.clone()]);
                    snippet.push(']');
                    last = r.end;
                }
                snippet.push_str(&frag[last..]);
                hit.heading = text(&s, f.title_en);
                hit.line_start = num(&s, f.line_start);
                hit.line_end = num(&s, f.line_end);
                hit.snippet = snippet.replace('\n', " ");
            }
            out.push(hit);
        }
        Ok(out)
    }
}
