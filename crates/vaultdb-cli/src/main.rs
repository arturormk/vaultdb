//! `vaultdb`: index, query and search a vault from the command line.
//!
//! Every command brings the index up to date first (cheap when little has
//! changed), so results always reflect the files on disk (C1).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value as Json, json};
use vaultdb_index::{Index, Options};

#[derive(Parser)]
#[command(
    name = "vaultdb",
    version,
    about = "A database over a folder of Markdown notes"
)]
struct Cli {
    /// The vault (a folder of Markdown files).
    #[arg(
        long,
        short = 'C',
        env = "VAULTDB_VAULT",
        default_value = ".",
        global = true
    )]
    vault: PathBuf,
    /// Index file. Default: <vault>/.vaultdb/index.sqlite
    #[arg(long, env = "VAULTDB_INDEX", global = true)]
    index: Option<PathBuf>,
    /// Output format.
    #[arg(long, value_enum, default_value_t = Format::Table, global = true)]
    format: Format,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Format {
    Table,
    Json,
}

#[derive(Subcommand)]
enum Cmd {
    /// Bring the index up to date and report what changed.
    Index {
        /// Hash every file, even those whose size and mtime are unchanged.
        #[arg(long)]
        full: bool,
        /// Delete the index and build it again.
        #[arg(long)]
        rebuild: bool,
    },
    /// Run a VaultDB SQL query, e.g. "SELECT path, status FROM documents WHERE quantity > 1".
    Query {
        sql: String,
        #[arg(long, default_value_t = 100)]
        limit: usize,
        /// Print the SQL the query is rewritten to instead of running it.
        #[arg(long)]
        explain: bool,
    },
    /// Full-text search: words, "phrases", a OR b, -exclude, prefix*.
    Search {
        query: String,
        /// VaultDB SQL condition on documents, e.g. "folder = 'essays'".
        #[arg(long, short = 'w')]
        r#where: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
    },
    /// Show the vault and index status.
    Info,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            eprintln!("vaultdb: {e}");
            ExitCode::from(2)
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let opts = Options {
        index_path: cli.index.clone(),
        ..Default::default()
    };
    if let Cmd::Index { rebuild: true, .. } = cli.cmd {
        let path = cli
            .index
            .clone()
            .unwrap_or_else(|| cli.vault.join(".vaultdb").join("index.sqlite"));
        for suffix in ["", "-wal", "-shm", "-journal"] {
            let p = PathBuf::from(format!("{}{suffix}", path.display()));
            if p.exists() {
                std::fs::remove_file(&p)?;
            }
        }
    }
    let mut index = Index::open(&cli.vault, opts)?;
    let full = matches!(cli.cmd, Cmd::Index { full: true, .. });
    let report = index.sync(full)?;
    for e in &report.errors {
        eprintln!("warning: {e}");
    }
    let out = &mut std::io::stdout().lock();
    match cli.cmd {
        Cmd::Index { .. } => {
            if cli.format == Format::Json {
                let v = json!({
                    "files": report.files, "documents": report.documents, "added": report.added,
                    "updated": report.updated, "removed": report.removed, "touched": report.touched,
                    "errors": report.errors, "elapsed_ms": report.elapsed_ms as u64, "rebuilt": index.rebuilt,
                });
                writeln!(out, "{v}")?;
            } else {
                writeln!(
                    out,
                    "{} files, {} documents: {} added, {} updated, {} removed{} ({} ms{})",
                    report.files,
                    report.documents,
                    report.added,
                    report.updated,
                    report.removed,
                    if report.touched > 0 {
                        format!(", {} touched", report.touched)
                    } else {
                        String::new()
                    },
                    report.elapsed_ms,
                    if index.rebuilt { ", new index" } else { "" },
                )?;
            }
        }
        Cmd::Query {
            sql,
            limit,
            explain,
        } => {
            if explain {
                writeln!(out, "{}", index.rewrite(&sql)?)?;
                return Ok(ExitCode::SUCCESS);
            }
            let r = index.query(&sql, limit)?;
            if cli.format == Format::Json {
                let rows: Vec<Json> = r
                    .rows
                    .iter()
                    .map(|row| {
                        Json::Object(r.columns.iter().cloned().zip(row.iter().cloned()).collect())
                    })
                    .collect();
                writeln!(
                    out,
                    "{}",
                    json!({ "columns": r.columns, "rows": rows, "truncated": r.truncated })
                )?;
            } else {
                let cells: Vec<Vec<String>> = r
                    .rows
                    .iter()
                    .map(|row| row.iter().map(cell).collect())
                    .collect();
                table(out, &r.columns, &cells)?;
                let n = r.rows.len();
                let more = if r.truncated {
                    format!(" (limit {limit} reached; use --limit)")
                } else {
                    String::new()
                };
                writeln!(out, "{n} row{}{more}", if n == 1 { "" } else { "s" })?;
            }
        }
        Cmd::Search {
            query,
            r#where,
            limit,
        } => {
            let hits = index.search(&query, r#where.as_deref(), limit)?;
            if cli.format == Format::Json {
                let v: Vec<Json> = hits
                    .iter()
                    .map(|h| {
                        json!({ "path": h.path, "heading": h.heading, "line_start": h.line_start,
                                "line_end": h.line_end, "snippet": h.snippet, "score": h.score })
                    })
                    .collect();
                writeln!(out, "{}", Json::Array(v))?;
            } else {
                for h in &hits {
                    let head = if h.heading.is_empty() {
                        String::new()
                    } else {
                        format!(" § {}", h.heading)
                    };
                    writeln!(out, "{}:{}-{}{head}", h.path, h.line_start, h.line_end)?;
                    if !h.snippet.is_empty() {
                        writeln!(
                            out,
                            "    {}",
                            h.snippet.split_whitespace().collect::<Vec<_>>().join(" ")
                        )?;
                    }
                }
                if hits.is_empty() {
                    writeln!(out, "no matches")?;
                    return Ok(ExitCode::from(1));
                }
            }
        }
        Cmd::Info => {
            let i = index.info()?;
            let v = json!({
                "vault": i.vault, "index": i.index, "schema": i.schema, "analyzer": i.analyzer,
                "files": i.files, "documents": i.documents, "frontmatter_errors": i.fm_errors,
                "links": i.links, "unresolved_links": i.unresolved_links, "conflict_copies": i.conflicts,
                "last_sync": i.last_sync,
            });
            if cli.format == Format::Json {
                writeln!(out, "{v}")?;
            } else {
                for (k, val) in v.as_object().into_iter().flatten() {
                    writeln!(out, "{k:<20} {}", cell(val))?;
                }
            }
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn cell(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn table(out: &mut impl Write, cols: &[String], rows: &[Vec<String>]) -> std::io::Result<()> {
    const MAX: usize = 60;
    let clip = |s: &str| -> String {
        let s = s.replace('\n', " ");
        if s.chars().count() > MAX {
            format!("{}…", s.chars().take(MAX - 1).collect::<String>())
        } else {
            s
        }
    };
    let mut w: Vec<usize> = cols.iter().map(|c| c.chars().count().min(MAX)).collect();
    for r in rows {
        for (i, c) in r.iter().enumerate() {
            w[i] = w[i].max(clip(c).chars().count());
        }
    }
    let line = |cells: Vec<String>| -> String {
        cells
            .iter()
            .zip(&w)
            .map(|(c, w)| format!("{c:<w$}"))
            .collect::<Vec<_>>()
            .join("  ")
            .trim_end()
            .to_string()
    };
    writeln!(out, "{}", line(cols.iter().map(|c| clip(c)).collect()))?;
    writeln!(
        out,
        "{}",
        w.iter()
            .map(|n| "-".repeat(*n))
            .collect::<Vec<_>>()
            .join("  ")
    )?;
    for r in rows {
        writeln!(out, "{}", line(r.iter().map(|c| clip(c)).collect()))?;
    }
    Ok(())
}
