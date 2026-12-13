//! query-lab: SQLite vs DuckDB as VaultDB's query engine (spike 2).
//!
//!     query-lab generate <dir> --docs N [--seed S]     synthetic inventory vault
//!     query-lab sql <vault> "<query>"             rewritten SQL + results per engine
//!     query-lab suite <vault>                     run the query suite on every engine, compare
//!     query-lab bench <vault> [--updates N] [--db-dir DIR]
//!                                                 load time, DB size, update latency, query latency

use query_lab::engines::{self, Cell, Engine, R};
use query_lab::{rewrite, vault};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// Queries exercising the blueprint examples and late typing.
const SUITE: &[(&str, &str)] = &[
    (
        "bp15a filter (blueprint §15)",
        "SELECT name, location, quantity FROM documents WHERE type = 'inventory-item' AND category = 'adapters' ORDER BY name",
    ),
    (
        "bp15b sum by location",
        "SELECT location, SUM(quantity) AS total FROM documents WHERE type = 'inventory-item' GROUP BY location ORDER BY location",
    ),
    (
        "bp15c AS_RESISTANCE",
        "SELECT name, resistance, AS_RESISTANCE(resistance, 'ohm') AS ohms FROM documents WHERE AS_RESISTANCE(resistance, 'ohm') > 470 ORDER BY name",
    ),
    (
        "bp26 location IS NULL",
        "SELECT path, name, location FROM documents WHERE type = 'inventory-item' AND location IS NULL ORDER BY path",
    ),
    (
        "kind: missing/null/text",
        "SELECT kind(location) AS k, COUNT(*) AS n FROM documents WHERE type = 'inventory-item' GROUP BY k ORDER BY k",
    ),
    (
        "implicit numeric >=",
        "SELECT COUNT(*) FROM documents WHERE quantity >= 10",
    ),
    (
        "failed conversions",
        "SELECT quantity, COUNT(*) AS n FROM documents WHERE quantity IS NOT NULL AND as_number(quantity) IS NULL GROUP BY quantity ORDER BY quantity",
    ),
    (
        "list contains",
        "SELECT COUNT(*) FROM documents WHERE contains(tags, 'usb-c')",
    ),
    (
        "nested map field",
        "SELECT COUNT(*), AVG(as_number(get(dimensions, 'w'))) FROM documents WHERE get(dimensions, 'unit') = 'mm'",
    ),
    (
        "dates, mixed formats",
        "SELECT substr(as_date(purchased), 1, 4) AS year, COUNT(*) AS n FROM documents WHERE as_date(purchased) IS NOT NULL GROUP BY year ORDER BY year",
    ),
    (
        "unparseable dates",
        "SELECT COUNT(*) FROM documents WHERE purchased IS NOT NULL AND as_date(purchased) IS NULL",
    ),
    (
        "join via wikilink",
        "SELECT l.room, COUNT(*) AS n FROM documents d JOIN documents l ON l.basename = link_text(d.location) WHERE d.type = 'inventory-item' GROUP BY l.room ORDER BY l.room",
    ),
    (
        "property discovery",
        "SELECT key, COUNT(DISTINCT path) AS docs FROM properties WHERE idx IS NULL GROUP BY key ORDER BY docs DESC, key LIMIT 15",
    ),
    (
        "list items via properties",
        "SELECT value, COUNT(*) AS n FROM properties WHERE key IN ('tags', 'keywords') AND idx IS NOT NULL GROUP BY value ORDER BY n DESC, value LIMIT 10",
    ),
    (
        "folder counts",
        "SELECT folder, COUNT(*) AS n FROM documents GROUP BY folder ORDER BY n DESC, folder LIMIT 10",
    ),
    (
        "type variants",
        "SELECT type, COUNT(*) AS n FROM documents GROUP BY type ORDER BY n DESC, type LIMIT 10",
    ),
    (
        "top quantities",
        "SELECT name, quantity FROM documents WHERE quantity > 0 ORDER BY as_number(quantity) DESC, name LIMIT 5",
    ),
    (
        "notes: keyword search",
        "SELECT COUNT(*) FROM documents WHERE contains(keywords, 'Software Curatorship')",
    ),
    (
        "notes: published per month",
        "SELECT substr(as_date(published_date), 1, 7) AS month, COUNT(*) AS n FROM documents WHERE published_date IS NOT NULL GROUP BY month ORDER BY month LIMIT 12",
    ),
];

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("generate" | "gen") if args.len() >= 2 => generate(&args[1], &args[2..]),
        Some("sql") if args.len() == 3 => sql(Path::new(&args[1]), &args[2]),
        Some("suite") if args.len() == 2 => suite(Path::new(&args[1])),
        Some("bench") if args.len() >= 2 => bench(Path::new(&args[1]), &args[2..]),
        _ => {
            eprintln!(
                "usage: query-lab generate <dir> --docs N [--seed S] | sql <vault> <query> | suite <vault> | bench <vault> [--updates N] [--db-dir DIR]"
            );
            return ExitCode::from(2);
        }
    };
    match res {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}

fn opt<T: std::str::FromStr>(args: &[String], name: &str, default: T) -> R<T>
where
    T::Err: std::error::Error + 'static,
{
    match args.iter().position(|a| a == name) {
        Some(i) => Ok(args
            .get(i + 1)
            .ok_or(format!("{name} needs a value"))?
            .parse()?),
        None => Ok(default),
    }
}

fn generate(dir: &str, args: &[String]) -> R<bool> {
    let n: usize = opt(args, "--docs", 1000)?;
    let seed: u64 = opt(args, "--seed", 1)?;
    let root = PathBuf::from(dir);
    let files = vault::generate(n, seed);
    for (rel, content) in &files {
        let p = root.join(rel);
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(p, content)?;
    }
    println!("wrote {} files to {}", files.len(), root.display());
    Ok(true)
}

type Loaded = (Vec<vault::Doc>, Vec<Box<dyn Engine>>);

fn load_all(root: &Path) -> R<Loaded> {
    let docs = vault::read_vault(root)?;
    let mut engines = Vec::new();
    for name in engines::available() {
        let mut e = engines::open(name, None)?;
        e.load(&docs)?;
        engines.push(e);
    }
    Ok((docs, engines))
}

fn render(rows: &[Vec<Cell>]) -> Vec<String> {
    rows.iter()
        .map(|r| {
            r.iter()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" | ")
        })
        .collect()
}

fn sql(root: &Path, query: &str) -> R<bool> {
    let rewritten = rewrite::rewrite(query)?;
    println!("rewritten: {rewritten}\n");
    let (_, engines) = load_all(root)?;
    for e in &engines {
        println!("== {}", e.name());
        match e.query(&rewritten) {
            Ok(rows) => render(&rows)
                .iter()
                .take(50)
                .for_each(|r| println!("  {r}")),
            Err(err) => println!("  ERROR: {err}"),
        }
    }
    Ok(true)
}

fn suite(root: &Path) -> R<bool> {
    let (docs, engines) = load_all(root)?;
    println!(
        "{} documents; engines: {}\n",
        docs.len(),
        engines::available().join(", ")
    );
    let mut ok = true;
    for (name, q) in SUITE {
        let rewritten = match rewrite::rewrite(q) {
            Ok(s) => s,
            Err(e) => {
                println!("✗ {name}: rewrite failed: {e}");
                ok = false;
                continue;
            }
        };
        let results: Vec<(&str, Result<Vec<String>, String>)> = engines
            .iter()
            .map(|e| {
                (
                    e.name(),
                    e.query(&rewritten)
                        .map(|r| render(&r))
                        .map_err(|e| e.to_string()),
                )
            })
            .collect();
        let first = &results[0].1;
        let agree = results.iter().all(|(_, r)| match (r, first) {
            (Ok(a), Ok(b)) => {
                let (mut a, mut b) = (a.clone(), b.clone());
                a.sort();
                b.sort();
                a == b
            }
            _ => false,
        });
        ok &= agree;
        let mark = if agree { "✓" } else { "✗" };
        match first {
            Ok(rows) if agree => {
                println!("{mark} {name} ({} rows)", rows.len());
                rows.iter().take(4).for_each(|r| println!("      {r}"));
            }
            _ => {
                println!("{mark} {name}: engines disagree");
                println!("      sql: {rewritten}");
                for (en, r) in &results {
                    match r {
                        Ok(rows) => println!(
                            "      {en}: {} rows: {:?}",
                            rows.len(),
                            rows.iter().take(4).collect::<Vec<_>>()
                        ),
                        Err(e) => println!("      {en}: ERROR {e}"),
                    }
                }
            }
        }
    }
    Ok(ok)
}

fn dir_size(paths: &[PathBuf]) -> u64 {
    paths
        .iter()
        .filter_map(|p| std::fs::metadata(p).ok())
        .map(|m| m.len())
        .sum()
}

fn ms(d: Duration) -> String {
    format!("{:.2}", d.as_secs_f64() * 1000.0)
}

fn bench(root: &Path, args: &[String]) -> R<bool> {
    let updates: usize = opt(args, "--updates", 500)?;
    let db_dir: PathBuf = opt(
        args,
        "--db-dir",
        std::env::temp_dir().join("query-lab-bench"),
    )?;
    std::fs::create_dir_all(&db_dir)?;

    let t = Instant::now();
    let docs = vault::read_vault(root)?;
    let read = t.elapsed();
    let rows: usize = docs.iter().map(|d| d.rows.len()).sum();
    println!(
        "{} documents, {} property rows; read + parse: {} ms\n",
        docs.len(),
        rows,
        ms(read)
    );

    let mut rng = vault::Rng(42);
    let picks: Vec<usize> = (0..updates).map(|_| rng.below(docs.len())).collect();
    for name in engines::available() {
        let file = db_dir.join(format!("{name}.db"));
        let side: Vec<PathBuf> = ["", "-wal", "-shm", ".wal"]
            .iter()
            .map(|s| PathBuf::from(format!("{}{s}", file.display())))
            .collect();
        side.iter().for_each(|p| {
            let _ = std::fs::remove_file(p);
        });
        let t = Instant::now();
        let mut e = engines::open(name, Some(&file))?;
        e.load(&docs)?;
        let _ = e.query(if name == "sqlite" {
            "PRAGMA wal_checkpoint(TRUNCATE)"
        } else {
            "CHECKPOINT"
        });
        let load = t.elapsed();
        let size = dir_size(&side);

        let mut lat: Vec<Duration> = Vec::with_capacity(updates);
        for &i in &picks {
            let t = Instant::now();
            e.update(&docs[i])?;
            lat.push(t.elapsed());
        }
        lat.sort();
        let pct = |p: f64| {
            lat.get(((lat.len() as f64 * p) as usize).min(lat.len().saturating_sub(1)))
                .copied()
                .unwrap_or_default()
        };
        println!("== {name}");
        println!(
            "  bulk load:     {} ms   database size: {:.1} MB",
            ms(load),
            size as f64 / 1e6
        );
        if !lat.is_empty() {
            println!(
                "  single-doc update: p50 {} ms  p99 {} ms  max {} ms ({updates} updates)",
                ms(pct(0.5)),
                ms(pct(0.99)),
                ms(*lat.last().unwrap())
            );
        }
        // Bursts (e.g. a git checkout): 100 documents per transaction.
        let batch: Vec<&vault::Doc> = picks.iter().take(100).map(|&i| &docs[i]).collect();
        if !batch.is_empty() {
            let t = Instant::now();
            e.update_many(&batch)?;
            let d = t.elapsed();
            println!(
                "  batched update: {} docs in {} ms ({:.3} ms/doc)",
                batch.len(),
                ms(d),
                d.as_secs_f64() * 1000.0 / batch.len() as f64
            );
        }
        println!("  queries (median of 5 runs, ms):");
        for (qname, q) in SUITE {
            let sql = rewrite::rewrite(q)?;
            let mut times = Vec::new();
            let mut err = None;
            for _ in 0..5 {
                let t = Instant::now();
                if let Err(x) = e.query(&sql) {
                    err = Some(x.to_string());
                    break;
                }
                times.push(t.elapsed());
            }
            times.sort();
            match err {
                Some(x) => println!(
                    "    {:>9}  {qname}",
                    format!("ERR {}", &x[..x.len().min(40)])
                ),
                None => println!("    {:>9}  {qname}", ms(times[times.len() / 2])),
            }
        }
        println!();
    }
    Ok(true)
}
