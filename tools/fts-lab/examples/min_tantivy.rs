//! Minimal Tantivy program, to measure the binary-size cost of the dependency.
use tantivy::collector::TopDocs;
use tantivy::query::QueryParser;
use tantivy::schema::{Schema, TEXT};
use tantivy::{Index, doc};

fn main() -> tantivy::Result<()> {
    let mut sb = Schema::builder();
    let body = sb.add_text_field("body", TEXT);
    let index = Index::create_in_ram(sb.build());
    let mut w = index.writer(15_000_000)?;
    w.add_document(doc!(body => std::env::args().nth(1).unwrap_or_default()))?;
    w.commit()?;
    let q = QueryParser::for_index(&index, vec![body])
        .parse_query("hello")
        .expect("query");
    let n = index
        .reader()?
        .searcher()
        .search(&q, &TopDocs::with_limit(1).order_by_score())?
        .len();
    println!("{n}");
    Ok(())
}
