//! Minimal SQLite FTS5 program, to measure the binary-size cost of the dependency.
fn main() -> rusqlite::Result<()> {
    let c = rusqlite::Connection::open_in_memory()?;
    c.execute_batch("CREATE VIRTUAL TABLE t USING fts5(body)")?;
    c.execute(
        "INSERT INTO t VALUES (?1)",
        [std::env::args().nth(1).unwrap_or_default()],
    )?;
    let n: i64 = c.query_row("SELECT count(*) FROM t WHERE t MATCH 'hello'", [], |r| {
        r.get(0)
    })?;
    println!("{n}");
    Ok(())
}
