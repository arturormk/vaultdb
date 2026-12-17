//! `vaultdb`: index, query, search, read and edit a vault from the command line.
//!
//! Index, query, changes, search and info bring the index up to date first (cheap when
//! little has changed), so results always reflect the files on disk (C1).
//! Writes go through the engine: verified against a revision, never silently
//! overwriting an external change (C12), and visible to the next query.
//!
//! Exit codes: 0 success, 1 no search match, 2 error, 3 conflict (the file is
//! not at the expected revision; nothing was written).

use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand, ValueEnum};
use serde_json::{Value as Json, json};
use vaultdb_engine::{
    BodyEdit, BodyReport, Error as EngineError, GrepOptions, Match, MoveOptions, Op, Options,
    Params, Value, Vault, Written,
};
use vaultdb_server::ops::{
    AttachOut, BatchArgs, BodyEditArg, ChangesArgs, DeleteOut, MoveOut, ReplaceFileOut,
};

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
    /// Hidden folders that are part of the vault (comma-separated; replaces
    /// the default, `.agents`). Every other hidden folder is ignored.
    #[arg(
        long,
        env = "VAULTDB_INCLUDE_HIDDEN",
        value_delimiter = ',',
        global = true
    )]
    include_hidden: Option<Vec<String>>,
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
        /// Values for the placeholders (`?`, `:name`) as JSON: an array, or
        /// an object, e.g. '[1000, "active"]'. They are never part of the SQL text.
        #[arg(long, value_name = "JSON")]
        params: Option<String>,
    },
    /// Changes to the vault's files after a cursor: created, modified,
    /// deleted, moved. Without --since, prints the current cursor.
    Changes {
        /// The cursor a previous call printed.
        #[arg(long)]
        since: Option<String>,
        /// Only changes in this folder and its subfolders.
        #[arg(long)]
        folder: Option<String>,
        #[arg(long, default_value_t = 500)]
        limit: i64,
        /// When nothing changed yet, wait up to this many seconds (at most
        /// 60) for a change.
        #[arg(long, default_value_t = 0.0)]
        wait: f64,
    },
    /// Full-text search: words, "phrases", a OR b, -exclude, prefix*.
    Search {
        query: String,
        /// VaultDB SQL condition on documents, e.g. "folder = 'essays'".
        #[arg(long, short = 'w')]
        r#where: Option<String>,
        #[arg(long, default_value_t = 10)]
        limit: usize,
        /// Match notes with any of the words, instead of every group.
        #[arg(long)]
        any: bool,
        /// Values for the placeholders (`?`, `:name`) as JSON: an array, or
        /// an object, e.g. '[1000, "active"]'. They are never part of the SQL text.
        #[arg(long, value_name = "JSON")]
        params: Option<String>,
    },
    /// Find lines containing a substring (or matching --regex) in the vault's
    /// notes. For words, prefer `search`.
    Grep {
        pattern: String,
        /// The pattern is a regular expression.
        #[arg(long, short = 'E')]
        regex: bool,
        /// Match case exactly.
        #[arg(long, short = 's')]
        case_sensitive: bool,
        /// VaultDB SQL condition on documents, e.g. "folder = 'Projects'".
        #[arg(long, short = 'w')]
        r#where: Option<String>,
        /// Lines of context around each match.
        #[arg(long, default_value_t = 1)]
        context: usize,
        #[arg(long, default_value_t = 50)]
        limit: usize,
        /// Values for the placeholders (`?`, `:name`) as JSON: an array, or
        /// an object, e.g. '[1000, "active"]'. They are never part of the SQL text.
        #[arg(long, value_name = "JSON")]
        params: Option<String>,
    },
    /// Serve the vault over MCP (stdio, or streamable HTTP at /mcp) and a JSON
    /// API (/api), keeping the index current as files change.
    Serve {
        /// Serve MCP over stdin/stdout (for agents that start VaultDB themselves).
        #[arg(long, conflicts_with = "port")]
        stdio: bool,
        /// HTTP port on 127.0.0.1.
        #[arg(long, default_value_t = 8765)]
        port: u16,
        /// Do not watch the vault (the index is synced at start only).
        #[arg(long)]
        no_watch: bool,
        /// Append the log to this file instead of stderr.
        #[arg(long)]
        log: Option<PathBuf>,
        /// Replace the HTTP token (<vault>/.vaultdb/server.token) with a new one,
        /// and the key of signed links (<vault>/.vaultdb/link.key), revoking every link.
        #[arg(long, conflicts_with = "stdio")]
        rotate_token: bool,
        /// Also serve LoginProxy on this Unix socket (mode 0660; give LoginProxy
        /// access through its group or directory). LoginProxy authenticates every
        /// request there and forwards the user's identity instead of the token.
        #[arg(long, value_name = "PATH", conflicts_with = "stdio")]
        gateway_socket: Option<PathBuf>,
        /// The URL LoginProxy serves the vault at (e.g. https://vault.example.org),
        /// so links made with sign_url through the socket are absolute.
        #[arg(long, value_name = "URL", requires = "gateway_socket")]
        public_url: Option<String>,
    },
    /// Show the vault and index status.
    Info,
    /// Print a file. With --format json: path, revision, properties and content.
    Read {
        /// One or more paths. With several, each file is printed after a
        /// `==> path <==` line (JSON: {notes, errors}).
        #[arg(required = true)]
        paths: Vec<String>,
        /// Print only the text after the frontmatter.
        #[arg(long)]
        body: bool,
    },
    /// Create a note that does not exist yet, with properties KEY=VALUE.
    Create {
        path: String,
        #[arg(value_name = "KEY=VALUE")]
        props: Vec<String>,
        /// Body text (default: empty).
        #[arg(long, conflicts_with = "stdin")]
        body: Option<String>,
        /// Read the body from standard input.
        #[arg(long)]
        stdin: bool,
        #[command(flatten)]
        values: ValueArgs,
    },
    /// Set properties. VALUE is JSON if it parses (5, true, null, ["a","b"]), else text.
    Set {
        path: String,
        #[arg(value_name = "KEY=VALUE", required = true)]
        assignments: Vec<String>,
        #[command(flatten)]
        values: ValueArgs,
        #[command(flatten)]
        expect: Expect,
    },
    /// Remove properties.
    Unset {
        path: String,
        #[arg(required = true)]
        keys: Vec<String>,
        #[command(flatten)]
        expect: Expect,
    },
    /// Append an item to a list property.
    Append {
        path: String,
        #[arg(value_name = "KEY=VALUE")]
        assignment: String,
        #[command(flatten)]
        values: ValueArgs,
        #[command(flatten)]
        expect: Expect,
    },
    /// Remove the item at POSITION (from 0) of a list property.
    RemoveItem {
        path: String,
        key: String,
        position: usize,
        #[command(flatten)]
        expect: Expect,
    },
    /// Rename a property, keeping its value as written.
    RenameProp {
        path: String,
        from: String,
        to: String,
        #[command(flatten)]
        expect: Expect,
    },
    /// Edit a note's body: a JSON list of edits (as the MCP tool edit_body
    /// takes them), from EDITS or standard input. Line numbers and headings
    /// refer to the note as it is before the edits. Example:
    /// '[{"op":"append","heading":"Tasks","text":"- [ ] call Ana"}]'.
    /// Ops: replace_text {old,new}, set_task {line,done}, append
    /// {heading?,heading_line?,text}, replace_section {heading?,heading_line?,
    /// text,with_subsections?}.
    Edit {
        path: String,
        /// The edits as JSON (one edit object, or a list). Default: standard input.
        edits: Option<String>,
        #[command(flatten)]
        expect: Expect,
    },
    /// Mark a task done (or open, with --open). TASK is its text (or a part
    /// only that task has) or its line number.
    Task {
        path: String,
        task: String,
        /// Mark it open (`[ ]`) instead.
        #[arg(long)]
        open: bool,
        #[command(flatten)]
        expect: Expect,
    },
    /// Move or rename a note, attachment or folder and update every link to
    /// what moved. For a file, TO may be an existing folder or end in `/`
    /// (the name is kept); for a folder, TO is its new path.
    Mv {
        from: String,
        to: String,
        /// Move even if some links cannot be rewritten exactly (they break).
        #[arg(long)]
        allow_unfixed_links: bool,
        /// Do not touch links (they may break).
        #[arg(long, conflicts_with = "allow_unfixed_links")]
        no_links: bool,
        #[command(flatten)]
        expect: Expect,
    },
    /// Make several changes as one transaction: all of them, or none.
    /// STEPS is JSON: a list of steps (or `{"steps": [...]}`), each the
    /// arguments of update_properties, edit_body, create_note, replace_note
    /// or delete_note plus "op" naming it. Default: standard input.
    Batch { steps: Option<String> },
    /// Delete a file or folder into the vault's `.trash/` folder (a file
    /// also for good, with --permanent).
    Rm {
        path: String,
        /// Delete for good instead of moving it to `.trash/`.
        #[arg(long)]
        permanent: bool,
        #[command(flatten)]
        expect: Expect,
    },
    /// Store a local file (image, PDF, ...) in the vault at exactly PATH,
    /// never replacing anything; or, with --replace, give the attachment at
    /// PATH a new version of the same type (the old one goes to `.trash/`).
    Attach {
        /// The local file to read.
        file: std::path::PathBuf,
        /// Where it goes in the vault, name and extension included.
        path: String,
        /// Replace the file at PATH, which must be at this revision.
        #[arg(long, value_name = "REVISION", conflicts_with = "embed_in")]
        replace: Option<String>,
        /// Also embed it (`![[…]]`) in this note, in the same change.
        #[arg(long, value_name = "NOTE", requires = "note_revision")]
        embed_in: Option<String>,
        /// The note's revision (required with --embed-in).
        #[arg(long, value_name = "REVISION")]
        note_revision: Option<String>,
        /// Put the embed at the end of this section of the note.
        #[arg(long, requires = "embed_in")]
        heading: Option<String>,
    },
    /// Replace a whole file with standard input.
    Write {
        path: String,
        /// The revision being replaced (from `read --format json`). Required.
        #[arg(long, required = true)]
        expect: String,
    },
}

#[derive(clap::Args)]
struct ValueArgs {
    /// Treat every VALUE as text, even if it looks like JSON.
    #[arg(long)]
    string: bool,
}

#[derive(clap::Args)]
struct Expect {
    /// Only write if the file is at this revision. Without it, the edit
    /// applies to the file as it is now (still verified while writing).
    #[arg(long, value_name = "REVISION")]
    expect: Option<String>,
}

/// `--params`: a JSON array or object of placeholder values.
fn params(text: Option<&str>) -> Result<Params, String> {
    let j = text
        .map(|t| serde_json::from_str::<Json>(t).map_err(|e| format!("--params is not JSON: {e}")))
        .transpose()?;
    Params::from_json(j)
}

fn value(text: &str, args: &ValueArgs) -> Result<Value, String> {
    if !args.string
        && let Ok(j) = serde_json::from_str::<Json>(text)
    {
        return vaultdb_engine::yaml_value(&j);
    }
    Ok(Value::Str(text.to_string()))
}

fn assignment(a: &str, args: &ValueArgs) -> Result<(String, Value), String> {
    let (k, v) = a
        .split_once('=')
        .ok_or_else(|| format!("expected KEY=VALUE, got {a:?}"))?;
    if k.is_empty() {
        return Err(format!("empty property name in {a:?}"));
    }
    Ok((k.to_string(), value(v, args)?))
}

fn read_stdin() -> std::io::Result<String> {
    let mut s = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
    Ok(s)
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(e) => {
            let msg: Vec<String> = e.to_string().lines().map(safe).collect();
            eprintln!("vaultdb: {}", msg.join("\n  "));
            let conflict = e.downcast_ref::<EngineError>().is_some_and(|e| {
                let e = match e {
                    EngineError::Step { source, .. } => source.as_ref(),
                    e => e,
                };
                matches!(
                    e,
                    EngineError::Conflict { .. }
                        | EngineError::Changed { .. }
                        | EngineError::Interrupted(_)
                )
            });
            ExitCode::from(if conflict { 3 } else { 2 })
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode, Box<dyn std::error::Error>> {
    let opts = Options {
        index_path: cli.index.clone(),
        rebuild: matches!(cli.cmd, Cmd::Index { rebuild: true, .. }),
        ..Default::default()
    };
    let mut opts = opts;
    if let Some(list) = &cli.include_hidden {
        opts.scan.include_hidden = list
            .iter()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    if let Cmd::Serve {
        stdio,
        port,
        no_watch,
        log,
        rotate_token,
        gateway_socket,
        public_url,
    } = &cli.cmd
    {
        if let Some(u) = public_url
            && !(u.starts_with("https://") || u.starts_with("http://"))
        {
            return Err(format!("--public-url {u:?}: give an http:// or https:// URL").into());
        }
        let log = match log {
            Some(f) => vaultdb_server::Log::new(Box::new(
                std::fs::OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(f)?,
            )),
            None => vaultdb_server::Log::stderr(),
        };
        let serve = vaultdb_server::ServeOptions {
            vault: opts,
            watch: (!no_watch).then(Default::default),
        };
        let handle = vaultdb_server::start(&cli.vault, serve, &log)
            .map_err(|e| e as Box<dyn std::error::Error>)?;
        let rt = tokio::runtime::Runtime::new()?;
        if *stdio {
            rt.block_on(vaultdb_server::serve_stdio(handle, log))
                .map_err(|e| e as Box<dyn std::error::Error>)?;
        } else {
            let addr = std::net::SocketAddr::from(([127, 0, 0, 1], *port));
            let root = cli.vault.canonicalize()?;
            let (token, file) = vaultdb_server::auth::load_or_create(&root, *rotate_token)?;
            let link_key = vaultdb_server::auth::link_key(&root, *rotate_token)?;
            let http = vaultdb_server::serve_http(
                handle.clone(),
                log.clone(),
                addr,
                token,
                &file,
                link_key,
            );
            match gateway_socket {
                None => rt.block_on(http),
                #[cfg(unix)]
                Some(path) => rt.block_on(async {
                    let gw = vaultdb_server::serve_gateway(
                        handle,
                        log,
                        path,
                        link_key,
                        public_url.as_deref(),
                    );
                    tokio::try_join!(http, gw).map(|_| ())
                }),
                #[cfg(not(unix))]
                Some(_) => Err("--gateway-socket needs a Unix system".into()),
            }
            .map_err(|e| e as Box<dyn std::error::Error>)?;
        }
        return Ok(ExitCode::SUCCESS);
    }
    let mut vault = Vault::open(&cli.vault, opts)?;
    let reads_index = matches!(
        cli.cmd,
        Cmd::Index { .. }
            | Cmd::Query { .. }
            | Cmd::Changes { .. }
            | Cmd::Search { .. }
            | Cmd::Grep { .. }
            | Cmd::Info
    );
    let report = if reads_index {
        let full = matches!(cli.cmd, Cmd::Index { full: true, .. });
        let r = vault.sync(full)?;
        for e in &r.errors {
            eprintln!("warning: {}", safe(e));
        }
        r
    } else {
        Default::default()
    };
    let out = &mut std::io::stdout().lock();
    match cli.cmd {
        Cmd::Index { .. } => {
            if cli.format == Format::Json {
                let v = json!({
                    "files": report.files, "documents": report.documents, "added": report.added,
                    "updated": report.updated, "removed": report.removed, "touched": report.touched,
                    "errors": report.errors, "elapsed_ms": report.elapsed_ms as u64, "rebuilt": vault.index().rebuilt,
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
                    if vault.index().rebuilt {
                        ", new index"
                    } else {
                        ""
                    },
                )?;
            }
        }
        Cmd::Query {
            sql,
            limit,
            explain,
            params: p,
        } => {
            let p = params(p.as_deref())?;
            if explain {
                writeln!(out, "{}", vault.index().rewrite(&sql, &p)?)?;
                return Ok(ExitCode::SUCCESS);
            }
            let r = vault.query_with(&sql, &p, limit)?;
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
        Cmd::Changes {
            since,
            folder,
            limit,
            wait,
        } => {
            let args = ChangesArgs {
                since,
                folder,
                limit: Some(limit),
                wait: Some(wait),
            };
            let wait = vaultdb_server::ops::wait_of(&args).map_err(|f| f.message)?;
            let deadline = std::time::Instant::now() + wait;
            // No watcher here: sync now and then until something changed.
            let c = loop {
                let c = vaultdb_server::ops::changes(&mut vault, args.clone())
                    .map_err(|f| f.message)?;
                if !c.changes.is_empty()
                    || c.reset
                    || args.since.is_none()
                    || std::time::Instant::now() >= deadline
                {
                    break c;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                vault.sync(false)?;
            };
            if cli.format == Format::Json {
                writeln!(out, "{}", serde_json::to_value(&c)?)?;
            } else {
                let cols: Vec<String> = ["seq", "kind", "path", "old_path", "origin", "at"]
                    .map(String::from)
                    .to_vec();
                let rows: Vec<Vec<String>> = c
                    .changes
                    .iter()
                    .map(|x| {
                        vec![
                            x.seq.to_string(),
                            x.kind.clone(),
                            safe(&x.path),
                            x.old_path.as_deref().map(safe).unwrap_or_default(),
                            x.origin.clone(),
                            x.at.clone(),
                        ]
                    })
                    .collect();
                if !rows.is_empty() {
                    table(out, &cols, &rows)?;
                }
                if c.reset {
                    writeln!(
                        out,
                        "reset: the cursor cannot be continued; read the vault again, then use the new cursor"
                    )?;
                }
                writeln!(
                    out,
                    "cursor {}{}",
                    c.cursor,
                    if c.more { " (more)" } else { "" }
                )?;
            }
        }
        Cmd::Search {
            query,
            r#where,
            limit,
            any,
            params: p,
        } => {
            let mode = if any { Match::Any } else { Match::All };
            let p = params(p.as_deref())?;
            let r = vault.search_with(&query, r#where.as_deref(), &p, limit, mode)?;
            let explanation = r.explanation();
            if cli.format == Format::Json {
                let hits: Vec<Json> = r
                    .hits
                    .iter()
                    .map(|h| {
                        json!({ "path": h.path, "heading": h.heading, "line_start": h.line_start,
                                "line_end": h.line_end, "snippet": h.snippet, "score": h.score,
                                "matched": h.matched, "missing": h.missing })
                    })
                    .collect();
                let groups: Vec<Json> = r
                    .groups
                    .iter()
                    .map(|g| {
                        let tries: Vec<Json> = g
                            .suggestions
                            .iter()
                            .map(|x| json!({ "text": x.text, "notes": x.notes }))
                            .collect();
                        json!({ "group": g.text, "notes": g.notes, "suggestions": tries })
                    })
                    .collect();
                let v = json!({ "hits": hits, "partial": r.partial, "groups": groups,
                                "explanation": explanation });
                writeln!(out, "{v}")?;
            } else {
                if let Some(x) = &explanation {
                    writeln!(out, "{}\n", safe(x))?;
                }
                for h in &r.hits {
                    let head = if h.heading.is_empty() {
                        String::new()
                    } else {
                        format!(" § {}", safe(&h.heading))
                    };
                    let mut notes = vec![format!("in {}", h.matched.join(", "))];
                    if !h.missing.is_empty() {
                        notes.push(format!("missing {}", h.missing.join(", ")));
                    }
                    writeln!(
                        out,
                        "{}:{}-{}{head}  ({})",
                        safe(&h.path),
                        h.line_start,
                        h.line_end,
                        safe(&notes.join("; "))
                    )?;
                    if !h.snippet.is_empty() {
                        writeln!(
                            out,
                            "    {}",
                            safe(&h.snippet.split_whitespace().collect::<Vec<_>>().join(" "))
                        )?;
                    }
                }
                if r.hits.is_empty() && explanation.is_none() {
                    writeln!(out, "no matches")?;
                }
            }
            // Exit code 1: no note matches the whole query (partial hits or none).
            if r.hits.is_empty() || r.partial {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Grep {
            pattern,
            regex,
            case_sensitive,
            r#where,
            context,
            limit,
            params: p,
        } => {
            let p = params(p.as_deref())?;
            let r = vault.grep(&GrepOptions {
                pattern: &pattern,
                regex,
                case_sensitive,
                filter: r#where.as_deref(),
                params: Some(&p),
                context,
                limit,
            })?;
            if cli.format == Format::Json {
                let hits: Vec<Json> = r
                    .hits
                    .iter()
                    .map(|h| {
                        json!({ "path": h.path, "heading": h.heading, "line": h.line,
                                "line_start": h.line_start, "line_end": h.line_end, "snippet": h.snippet })
                    })
                    .collect();
                let v = json!({ "hits": hits, "matches": r.matches, "notes": r.notes,
                                "notes_searched": r.notes_searched, "truncated": r.truncated });
                writeln!(out, "{v}")?;
            } else {
                for h in &r.hits {
                    let head = if h.heading.is_empty() {
                        String::new()
                    } else {
                        format!(" § {}", safe(&h.heading))
                    };
                    writeln!(out, "{}:{}{head}", safe(&h.path), h.line)?;
                    for (i, text) in h.snippet.split('\n').enumerate() {
                        let n = h.line_start + i;
                        let mark = if n == h.line { '>' } else { ' ' };
                        writeln!(out, "  {mark} {n:>4}  {}", safe(text))?;
                    }
                }
                if r.truncated {
                    writeln!(
                        out,
                        "showing {} of {} matches in {} notes (use --limit, or narrow with -w)",
                        r.hits.len(),
                        r.matches,
                        r.notes
                    )?;
                }
                if r.hits.is_empty() {
                    writeln!(out, "no matches in {} notes", r.notes_searched)?;
                }
            }
            if r.hits.is_empty() {
                return Ok(ExitCode::from(1));
            }
        }
        Cmd::Info => {
            let i = vault.info()?;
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
        Cmd::Serve { .. } => unreachable!("handled above"),
        Cmd::Read { paths, body } => {
            let as_json = |d: &vaultdb_engine::Document| {
                let mut v = json!({ "path": d.path, "revision": d.revision, "frontmatter": d.fm_status,
                                    "properties": d.props, "body_line": d.body_line });
                if body {
                    v["body"] = json!(d.body());
                } else {
                    v["content"] = json!(d.content);
                }
                v
            };
            let text = |d: &vaultdb_engine::Document| {
                if body {
                    d.body().to_string()
                } else {
                    d.content.clone()
                }
            };
            if let [path] = paths.as_slice() {
                let d = match vault.read(path) {
                    // Not text (an image, a PDF): its details instead.
                    Err(vaultdb_engine::Error::NotText(_)) => {
                        let f = vault.file_info(path)?;
                        let dims = f.dimensions.map(|(w, h)| format!("{w}x{h}"));
                        if cli.format == Format::Json {
                            let mut v = json!({ "path": f.path, "revision": f.revision,
                                "size": f.size, "type": f.mime, "linked_from": f.linked_from });
                            if let Some((w, h)) = f.dimensions {
                                v["width"] = json!(w);
                                v["height"] = json!(h);
                            }
                            writeln!(out, "{v}")?;
                        } else {
                            writeln!(out, "path:        {}", safe(&f.path))?;
                            writeln!(out, "revision:    {}", f.revision)?;
                            writeln!(out, "size:        {} bytes", f.size)?;
                            writeln!(
                                out,
                                "type:        {}",
                                f.mime.as_deref().unwrap_or("unknown")
                            )?;
                            if let Some(d) = dims {
                                writeln!(out, "dimensions:  {d}")?;
                            }
                            let from: Vec<_> = f.linked_from.iter().map(|p| safe(p)).collect();
                            writeln!(out, "linked from: {}", from.join(", "))?;
                        }
                        return Ok(ExitCode::SUCCESS);
                    }
                    other => other?,
                };
                if cli.format == Format::Json {
                    writeln!(out, "{}", as_json(&d))?;
                } else {
                    out.write_all(text(&d).as_bytes())?;
                }
                return Ok(ExitCode::SUCCESS);
            }
            // Several: read what can be read, report the rest, exit 2 if any failed.
            let (mut notes, mut errors) = (Vec::new(), Vec::new());
            for (i, path) in paths.iter().enumerate() {
                match vault.read(path) {
                    Ok(d) if cli.format == Format::Json => notes.push(as_json(&d)),
                    Ok(d) => {
                        if i > 0 {
                            writeln!(out)?;
                        }
                        writeln!(out, "==> {} <==", safe(path))?;
                        let t = text(&d);
                        out.write_all(t.as_bytes())?;
                        if !t.ends_with('\n') {
                            writeln!(out)?;
                        }
                    }
                    Err(e) => {
                        let msg: Vec<String> = e.to_string().lines().map(safe).collect();
                        eprintln!("vaultdb: {}", msg.join("\n  "));
                        errors.push(json!({ "path": path, "message": e.to_string() }));
                    }
                }
            }
            if cli.format == Format::Json {
                writeln!(out, "{}", json!({ "notes": notes, "errors": errors }))?;
            }
            if !errors.is_empty() {
                return Ok(ExitCode::from(2));
            }
        }
        Cmd::Create {
            path,
            props,
            body,
            stdin,
            values,
        } => {
            let mut content = match (body, stdin) {
                (Some(b), _) => b,
                (None, true) => read_stdin()?,
                (None, false) => String::new(),
            };
            if !props.is_empty() {
                let ops = props
                    .iter()
                    .map(|a| assignment(a, &values).map(|(key, value)| Op::Set { key, value }))
                    .collect::<Result<Vec<_>, _>>()?;
                content = vaultdb_write::edit_all(&content, &ops)?;
            }
            report_write(out, cli.format, &vault.create(&path, &content)?)?;
        }
        Cmd::Set {
            path,
            assignments,
            values,
            expect,
        } => {
            let ops = assignments
                .iter()
                .map(|a| assignment(a, &values).map(|(key, value)| Op::Set { key, value }))
                .collect::<Result<Vec<_>, _>>()?;
            report_write(
                out,
                cli.format,
                &vault.edit(&path, &ops, expect.expect.as_deref())?,
            )?;
        }
        Cmd::Unset { path, keys, expect } => {
            let ops: Vec<Op> = keys.into_iter().map(|key| Op::Remove { key }).collect();
            report_write(
                out,
                cli.format,
                &vault.edit(&path, &ops, expect.expect.as_deref())?,
            )?;
        }
        Cmd::Append {
            path,
            assignment: a,
            values,
            expect,
        } => {
            let (key, item) = assignment(&a, &values)?;
            report_write(
                out,
                cli.format,
                &vault.edit(&path, &[Op::Append { key, item }], expect.expect.as_deref())?,
            )?;
        }
        Cmd::RemoveItem {
            path,
            key,
            position,
            expect,
        } => {
            let op = Op::RemoveItem {
                key,
                index: position,
            };
            report_write(
                out,
                cli.format,
                &vault.edit(&path, &[op], expect.expect.as_deref())?,
            )?;
        }
        Cmd::RenameProp {
            path,
            from,
            to,
            expect,
        } => {
            let op = Op::Rename { from, to };
            report_write(
                out,
                cli.format,
                &vault.edit(&path, &[op], expect.expect.as_deref())?,
            )?;
        }
        Cmd::Edit {
            path,
            edits,
            expect,
        } => {
            let text = match edits {
                Some(t) => t,
                None => read_stdin()?,
            };
            let j: Json =
                serde_json::from_str(&text).map_err(|e| format!("edits are not JSON: {e}"))?;
            let list = match j {
                Json::Array(a) => a,
                one => vec![one],
            };
            let edits = list
                .into_iter()
                .map(|e| {
                    serde_json::from_value::<BodyEditArg>(e)
                        .map_err(|e| format!("invalid edit: {e}"))
                        .and_then(|a| a.into_edit().map_err(|f| f.message))
                })
                .collect::<Result<Vec<_>, _>>()?;
            let (w, report) = vault.edit_body(&path, &edits, expect.expect.as_deref())?;
            report_edit(out, cli.format, &w, &report)?;
        }
        Cmd::Task {
            path,
            task,
            open,
            expect,
        } => {
            let (text, line) = match task.parse::<usize>() {
                Ok(n) => (None, Some(n)),
                Err(_) => (Some(task), None),
            };
            let edit = BodyEdit::SetTask {
                text,
                line,
                done: !open,
            };
            let (w, report) = vault.edit_body(&path, &[edit], expect.expect.as_deref())?;
            report_edit(out, cli.format, &w, &report)?;
        }
        Cmd::Mv {
            from,
            to,
            allow_unfixed_links,
            no_links,
            expect,
        } => {
            let opts = MoveOptions {
                update_links: !no_links,
                allow_unfixed_links,
            };
            let m = MoveOut::from(vault.move_path(&from, &to, expect.expect.as_deref(), &opts)?);
            if let Some(w) = &m.warning {
                eprintln!("warning: {}", safe(w));
            }
            for u in &m.unfixed_links {
                eprintln!("warning: link not updated, now points nowhere: {}", safe(u));
            }
            if cli.format == Format::Json {
                writeln!(out, "{}", serde_json::to_string(&m)?)?;
            } else {
                match &m.revision {
                    Some(rev) => writeln!(
                        out,
                        "moved {} -> {} {rev}",
                        safe(&m.path),
                        safe(&m.new_path)
                    )?,
                    None => writeln!(
                        out,
                        "moved {} -> {} ({} file{})",
                        safe(&m.path),
                        safe(&m.new_path),
                        m.files_moved,
                        if m.files_moved == 1 { "" } else { "s" }
                    )?,
                }
                for n in &m.updated_notes {
                    for l in &n.links {
                        writeln!(
                            out,
                            "  {}:{}: {} -> {}",
                            safe(&n.path),
                            l.line,
                            safe(&l.old),
                            safe(&l.new)
                        )?;
                    }
                }
                if !m.other_mentions.is_empty() {
                    writeln!(out, "other mentions of the old name (not changed):")?;
                    for x in &m.other_mentions {
                        writeln!(out, "  {}:{}: {}", safe(&x.path), x.line, safe(&x.text))?;
                    }
                }
            }
        }
        Cmd::Batch { steps } => {
            let text = match steps {
                Some(t) => t,
                None => read_stdin()?,
            };
            let j: Json =
                serde_json::from_str(&text).map_err(|e| format!("steps are not JSON: {e}"))?;
            let args = match j {
                Json::Array(_) => json!({ "steps": j }),
                other => other,
            };
            let args: BatchArgs =
                serde_json::from_value(args).map_err(|e| format!("invalid steps: {e}"))?;
            let b = match vaultdb_server::ops::batch(&mut vault, args) {
                Ok(b) => b,
                Err(f) => {
                    eprintln!("vaultdb: {}", safe(&f.message));
                    let conflict = f.kind == vaultdb_server::ops::Kind::Conflict;
                    return Ok(ExitCode::from(if conflict { 3 } else { 2 }));
                }
            };
            if let Some(w) = &b.warning {
                eprintln!("warning: {}", safe(w));
            }
            for p in &b.preserved_external_copies {
                eprintln!(
                    "warning: another program wrote during the change; its version is in {}",
                    safe(p)
                );
            }
            if cli.format == Format::Json {
                writeln!(out, "{}", serde_json::to_string(&b)?)?;
            } else if !b.changed {
                writeln!(out, "nothing changed")?;
            } else {
                for f in &b.files {
                    let what = match (&f.previous_revision, &f.revision, &f.trash_path) {
                        (_, None, Some(t)) => format!("moved to {}", safe(t)),
                        (_, None, None) => "deleted".to_string(),
                        (None, Some(r), _) => format!("created {r}"),
                        (Some(a), Some(b), _) if a == b => "unchanged".to_string(),
                        (Some(_), Some(r), _) => format!("now {r}"),
                    };
                    writeln!(out, "{}: {what}", safe(&f.path))?;
                }
            }
        }
        Cmd::Rm {
            path,
            permanent,
            expect,
        } => {
            let d =
                DeleteOut::from(vault.delete_path(&path, expect.expect.as_deref(), permanent)?);
            if let Some(w) = &d.warning {
                eprintln!("warning: {}", safe(w));
            }
            if cli.format == Format::Json {
                writeln!(out, "{}", serde_json::to_string(&d)?)?;
            } else {
                match &d.trash_path {
                    Some(t) => writeln!(out, "moved {} to {}", safe(&d.path), safe(t))?,
                    None => writeln!(out, "deleted {}", safe(&d.path))?,
                }
                if !d.linked_from.is_empty() {
                    writeln!(
                        out,
                        "still linked from (those links now point nowhere): {}",
                        d.linked_from
                            .iter()
                            .map(|p| safe(p))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )?;
                }
            }
        }
        Cmd::Attach {
            file,
            path,
            replace,
            embed_in,
            note_revision,
            heading,
        } => {
            let meta = std::fs::metadata(&file)
                .map_err(|e| format!("cannot read {}: {e}", file.display()))?;
            if meta.len() > vaultdb_engine::MAX_ATTACHMENT as u64 {
                return Err(format!(
                    "{}: {} bytes is over the limit of {} MB",
                    file.display(),
                    meta.len(),
                    vaultdb_engine::MAX_ATTACHMENT >> 20
                )
                .into());
            }
            let bytes =
                std::fs::read(&file).map_err(|e| format!("cannot read {}: {e}", file.display()))?;
            if let Some(expected) = replace {
                let r = ReplaceFileOut::from(vault.replace_file(&path, &bytes, &expected)?);
                if let Some(w) = &r.warning {
                    eprintln!("warning: {}", safe(w));
                }
                if cli.format == Format::Json {
                    writeln!(out, "{}", serde_json::to_string(&r)?)?;
                } else {
                    writeln!(out, "replaced {} {}", safe(&r.path), r.revision)?;
                    writeln!(
                        out,
                        "previous version kept at {}",
                        safe(&r.previous_version)
                    )?;
                    if !r.linked_from.is_empty() {
                        writeln!(
                            out,
                            "shown in: {}",
                            r.linked_from
                                .iter()
                                .map(|p| safe(p))
                                .collect::<Vec<_>>()
                                .join(", ")
                        )?;
                    }
                }
            } else {
                let embed = embed_in.map(|note| vaultdb_engine::Embed {
                    note,
                    expected: note_revision.unwrap_or_default(),
                    heading,
                });
                let a = AttachOut::from(vault.attach(&path, &bytes, embed.as_ref())?);
                if let Some(w) = &a.warning {
                    eprintln!("warning: {}", safe(w));
                }
                if cli.format == Format::Json {
                    writeln!(out, "{}", serde_json::to_string(&a)?)?;
                } else {
                    writeln!(out, "attached {} {}", safe(&a.path), a.revision)?;
                    if let Some(e) = &a.embedded {
                        writeln!(
                            out,
                            "embedded in {}:{} {}",
                            safe(&e.note),
                            e.line,
                            e.revision
                        )?;
                    }
                }
            }
        }
        Cmd::Write { path, expect } => {
            let content = read_stdin()?;
            report_write(out, cli.format, &vault.write(&path, &content, &expect)?)?;
        }
    }
    Ok(ExitCode::SUCCESS)
}

fn report_edit(
    out: &mut impl Write,
    format: Format,
    w: &Written,
    report: &BodyReport,
) -> std::io::Result<()> {
    for h in &report.hints {
        eprintln!("hint: {}", safe(h));
    }
    if format == Format::Json {
        warn_write(w);
        let edits: Vec<Json> = report
            .ranges
            .iter()
            .map(|r| json!({ "line_start": r.line_start, "line_end": r.line_end }))
            .collect();
        let v = json!({ "path": w.path, "revision": w.revision, "previous": w.previous,
                        "changed": w.changed, "preserved": w.preserved, "edits": edits });
        writeln!(out, "{v}")
    } else {
        report_write(out, format, w)
    }
}

/// What a write's caller should know besides its result, on stderr.
fn warn_write(w: &Written) {
    if let Some(p) = &w.preserved {
        eprintln!(
            "warning: another program wrote to {} while it was being replaced; that version is kept in {}",
            safe(&w.path),
            safe(p)
        );
    }
    if w.fallback {
        eprintln!("note: this filesystem lacks atomic exchange; a checked rename was used (D4)");
    }
    if let Some(e) = &w.index_warning {
        eprintln!(
            "warning: written, but the index was not refreshed: {}",
            safe(e)
        );
    }
}

fn report_write(out: &mut impl Write, format: Format, w: &Written) -> std::io::Result<()> {
    warn_write(w);
    if format == Format::Json {
        let v = json!({ "path": w.path, "revision": w.revision, "previous": w.previous,
                        "changed": w.changed, "preserved": w.preserved });
        writeln!(out, "{v}")
    } else if w.changed {
        writeln!(out, "wrote {} {}", safe(&w.path), w.revision)
    } else {
        writeln!(out, "unchanged {} {}", safe(&w.path), w.revision)
    }
}

/// Text for a terminal: whitespace controls become spaces and other control
/// characters (escape sequences in file names or notes) are dropped.
fn safe(s: &str) -> String {
    s.chars()
        .filter_map(|c| match c {
            '\n' | '\r' | '\t' => Some(' '),
            c if c.is_control() => None,
            c => Some(c),
        })
        .collect()
}

fn cell(v: &Json) -> String {
    match v {
        Json::Null => String::new(),
        Json::String(s) => safe(s),
        other => safe(&other.to_string()),
    }
}

fn table(out: &mut impl Write, cols: &[String], rows: &[Vec<String>]) -> std::io::Result<()> {
    const MAX: usize = 60;
    let clip = |s: &str| -> String {
        let s = safe(s);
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
