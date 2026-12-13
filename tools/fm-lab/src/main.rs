//! fm-lab: experiments with the frontmatter editor against real vaults.
//!
//!     fm-lab survey  <vault>                      constructs used, parse failures
//!     fm-lab torture <vault> [options]            random edits, verified
//!         --seed N        RNG seed (default 1)
//!         --ops N         edits per file (default 8)
//!         --oracle FILE   write JSONL cases for oracle.py (ruamel.yaml check)
//!         --write         write edited documents back (destructive!)
//!     fm-lab dump    <file>                       parsed model of one file

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use serde_json::{Value as Json, json};
use vaultdb_frontmatter::{Entry, Error, Kind, Node, Op, Style, Typed, Value, edit, parse};

const SKIP_DIRS: &[&str] = &[
    ".obsidian",
    ".trash",
    ".git",
    "node_modules",
    ".venv",
    "target",
];

fn markdown_files(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = std::fs::read_dir(&dir) else {
            continue;
        };
        for e in rd.flatten() {
            let p = e.path();
            let Ok(ft) = e.file_type() else { continue };
            if ft.is_dir() {
                if !SKIP_DIRS.contains(&e.file_name().to_string_lossy().as_ref()) {
                    stack.push(p);
                }
            } else if ft.is_file() && p.extension().is_some_and(|x| x == "md") {
                out.push(p);
            }
        }
    }
    out.sort();
    out
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let res = match args.first().map(String::as_str) {
        Some("survey") if args.len() == 2 => survey(Path::new(&args[1])),
        Some("torture") if args.len() >= 2 => torture(Path::new(&args[1]), &args[2..]),
        Some("dump") if args.len() == 2 => dump(Path::new(&args[1])),
        _ => {
            eprintln!(
                "usage: fm-lab survey <vault> | torture <vault> [--seed N] [--ops N] [--oracle FILE] [--write] | dump <file>"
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

type R<T> = Result<T, Box<dyn std::error::Error>>;

// ---------------------------------------------------------------------------
// survey

fn walk_node(n: &Node, doc: &str, c: &mut BTreeMap<String, usize>) {
    if n.decorated {
        *c.entry("anchored/tagged nodes".into()).or_default() += 1;
    }
    match &n.kind {
        Kind::Scalar(s) => {
            *c.entry(format!("scalar {:?}", s.style)).or_default() += 1;
            if s.style == Style::Plain && doc[n.start..n.end].contains('\n') {
                *c.entry("scalar Plain multi-line".into()).or_default() += 1;
            }
        }
        Kind::Seq { flow, items } => {
            *c.entry(format!("seq {}", if *flow { "flow" } else { "block" }))
                .or_default() += 1;
            items.iter().for_each(|i| walk_node(i, doc, c));
        }
        Kind::Map { flow, entries } => {
            *c.entry(format!("map {}", if *flow { "flow" } else { "block" }))
                .or_default() += 1;
            entries.iter().for_each(|e| walk_node(&e.value, doc, c));
        }
        Kind::Alias(_) => *c.entry("alias".into()).or_default() += 1,
    }
}

fn survey(root: &Path) -> R<bool> {
    let mut c: BTreeMap<String, usize> = BTreeMap::new();
    let mut failures = Vec::new();
    for p in markdown_files(root) {
        let doc = match std::fs::read_to_string(&p) {
            Ok(d) => d,
            Err(_) => {
                *c.entry("files: not UTF-8".into()).or_default() += 1;
                continue;
            }
        };
        *c.entry("files".into()).or_default() += 1;
        if doc.starts_with('\u{feff}') {
            *c.entry("files: BOM".into()).or_default() += 1;
        }
        if doc.contains("\r\n") {
            *c.entry("files: CRLF".into()).or_default() += 1;
        }
        match parse(&doc) {
            Ok(p) => match p.frontmatter {
                None => *c.entry("files: no frontmatter".into()).or_default() += 1,
                Some(fm) => {
                    *c.entry("files: frontmatter".into()).or_default() += 1;
                    if fm.entries.is_empty() {
                        *c.entry("files: empty frontmatter".into()).or_default() += 1;
                    }
                    if doc[fm.yaml.clone()]
                        .lines()
                        .any(|l| l.trim_start().starts_with('#') || l.contains(" #"))
                    {
                        *c.entry("files: frontmatter with '#' (comment?)".into())
                            .or_default() += 1;
                    }
                    let mut keys = std::collections::HashSet::new();
                    for e in &fm.entries {
                        *c.entry("top-level entries".into()).or_default() += 1;
                        if !keys.insert(&e.key) {
                            *c.entry("duplicate keys".into()).or_default() += 1;
                        }
                        if e.key_style != Style::Plain {
                            *c.entry("quoted keys".into()).or_default() += 1;
                        }
                        walk_node(&e.value, &doc, &mut c);
                    }
                }
            },
            Err(e) => {
                let kind = match &e {
                    Error::Syntax { .. } => "syntax error".to_string(),
                    other => format!("{other}"),
                };
                *c.entry(format!("files: parse failure ({kind})"))
                    .or_default() += 1;
                failures.push(format!(
                    "{}: {e}",
                    p.strip_prefix(root).unwrap_or(&p).display()
                ));
            }
        }
    }
    for (k, v) in &c {
        println!("{v:>7}  {k}");
    }
    if !failures.is_empty() {
        println!("\nParse failures:");
        failures.iter().for_each(|f| println!("  {f}"));
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// dump

fn dump(p: &Path) -> R<bool> {
    let doc = std::fs::read_to_string(p)?;
    let parsed = parse(&doc)?;
    println!("{:?}", parsed.split);
    if let Some(fm) = parsed.frontmatter {
        for e in &fm.entries {
            println!(
                "{:?} key {:?}  value {:?}",
                e.key,
                e.key_range,
                &doc[e.value.start..e.value.end]
            );
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&typed_json(&fm.typed()))?
        );
    }
    Ok(true)
}

// ---------------------------------------------------------------------------
// torture

/// Small deterministic PRNG (xorshift64*), to avoid a dependency.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, v: &'a [T]) -> &'a T {
        &v[self.below(v.len())]
    }
}

const NASTY: &[&str] = &[
    "plain",
    "two words",
    "",
    " lead",
    "trail ",
    "yes",
    "No",
    "on",
    "y",
    "null",
    "~",
    "true",
    "123",
    "0123",
    "1.5",
    "1e3",
    "1_000",
    "0x1F",
    ".inf",
    "2025-10-25",
    "2025-10-25 10:00:00",
    "12:30",
    "[[Link]]",
    "[[Link|Alias]]",
    "![[img.png]]",
    "- dash",
    "-dash",
    "? q",
    "with: colon",
    "a:b",
    "#hash",
    "a #b",
    "a#b",
    "multi\nline",
    "trailing\n",
    "tab\there",
    "quote ' single",
    "quote \" double",
    "back\\slash",
    "emoji 🙂",
    "ñandú — “curly”",
    "@at",
    "%pct",
    "*star",
    "&amp",
    "!bang",
    "|pipe",
    ">gt",
    "{x: 1}",
    "[a, b]",
    "a, b",
    "=",
    "<<",
    "bell\u{7}",
    "bom\u{feff}x",
    "nbsp\u{a0}x",
    "line\u{2028}sep",
    "---",
    "...",
    "key: value # c",
    "'",
    "\"",
    "\\",
    "4k7",
    "4R7",
    "100 nF",
    "1 kΩ",
];

fn random_scalar(r: &mut Rng) -> Value {
    match r.below(10) {
        0 => Value::Int(r.next() as i64 >> r.below(60)),
        1 => Value::Float([1.5, -0.25, 1e20, 3.0, 1e-7, f64::INFINITY][r.below(6)]),
        2 => Value::Bool(r.below(2) == 0),
        3 => Value::Null,
        _ => Value::str(*r.pick(NASTY)),
    }
}

fn random_value(r: &mut Rng) -> Value {
    match r.below(10) {
        0..=5 => random_scalar(r),
        6..=7 => Value::List((0..r.below(4)).map(|_| random_scalar(r)).collect()),
        8 => Value::List(vec![random_scalar(r), Value::List(vec![random_scalar(r)])]),
        _ => Value::Map(
            (0..r.below(3))
                .map(|i| (format!("{}{i}", r.pick(NASTY)), random_scalar(r)))
                .collect(),
        ),
    }
}

fn random_key(r: &mut Rng) -> String {
    let base = *r.pick(&[
        "new",
        "added key",
        "x:y",
        "#k",
        "yes",
        "123",
        "ñ",
        "tags",
        "a b",
    ]);
    format!("{base}{}", r.below(3))
}

fn random_op(r: &mut Rng, entries: &[Entry]) -> Op {
    let existing = |r: &mut Rng| -> String {
        if entries.is_empty() {
            random_key(r)
        } else {
            r.pick(entries).key.clone()
        }
    };
    let lists: Vec<&Entry> = entries
        .iter()
        .filter(|e| matches!(e.value.kind, Kind::Seq { .. }))
        .collect();
    match r.below(12) {
        0..=3 => Op::Set {
            key: existing(r),
            value: random_value(r),
        },
        4 => Op::Set {
            key: random_key(r),
            value: random_value(r),
        },
        5 => Op::Remove { key: existing(r) },
        6 => Op::Rename {
            from: existing(r),
            to: random_key(r),
        },
        7..=9 => {
            let key = if lists.is_empty() || r.below(4) == 0 {
                existing(r)
            } else {
                r.pick(&lists).key.clone()
            };
            Op::Append {
                key,
                item: random_scalar(r),
            }
        }
        _ => match lists.is_empty() {
            true => Op::RemoveItem {
                key: existing(r),
                index: 0,
            },
            false => {
                let e = r.pick(&lists);
                let n = if let Kind::Seq { items, .. } = &e.value.kind {
                    items.len()
                } else {
                    1
                };
                Op::RemoveItem {
                    key: e.key.clone(),
                    index: r.below(n + 1),
                }
            }
        },
    }
}

fn op_name(op: &Op) -> &'static str {
    match op {
        Op::Set { .. } => "set",
        Op::Remove { .. } => "remove",
        Op::Rename { .. } => "rename",
        Op::Append { .. } => "append",
        Op::RemoveItem { .. } => "remove-item",
    }
}

fn err_name(e: &Error) -> String {
    match e {
        Error::Unsupported(m) => format!("refused: unsupported ({m})"),
        Error::Syntax { .. } => "refused: syntax error in file".into(),
        Error::Unterminated => "refused: unterminated frontmatter".into(),
        Error::NotFound(_) => "refused: not found".into(),
        Error::AlreadyExists(_) => "refused: already exists".into(),
        Error::TypeMismatch { .. } => "refused: type mismatch".into(),
        Error::IndexOutOfRange { .. } => "refused: index out of range".into(),
        Error::Verification(_) => "BUG: verification failed".into(),
    }
}

/// Region of the old document an edit may touch.
fn allowed_region(doc: &str, op: &Op) -> std::ops::Range<usize> {
    let parsed = parse(doc).expect("parsed before");
    let Some(fm) = parsed.frontmatter else {
        return parsed.split.bom..parsed.split.bom;
    };
    let key = match op {
        Op::Rename { from, .. } => from,
        Op::Set { key, .. }
        | Op::Remove { key }
        | Op::Append { key, .. }
        | Op::RemoveItem { key, .. } => key,
    };
    match fm.get(key) {
        None => fm.yaml.end..fm.yaml.end,
        Some(e) => {
            let start = doc[..e.key_range.start].rfind('\n').map_or(0, |i| i + 1);
            let end_pos = e.value.end.max(e.colon_end);
            let end = if end_pos > 0 && doc.as_bytes()[end_pos - 1] == b'\n' {
                end_pos
            } else {
                doc[end_pos..]
                    .find('\n')
                    .map_or(doc.len(), |i| end_pos + i + 1)
            };
            start..end
        }
    }
}

/// Check that only bytes inside `region` of `old` changed: everything before the
/// region and everything after it must be identical in `new`.
fn local(old: &str, new: &str, region: std::ops::Range<usize>) -> bool {
    let tail = old.len() - region.end;
    new.len() >= region.start + tail
        && old.as_bytes()[..region.start] == new.as_bytes()[..region.start]
        && old.as_bytes()[region.end..] == new.as_bytes()[new.len() - tail..]
}

fn typed_json(t: &Typed) -> Json {
    match t {
        Typed::Null => Json::Null,
        Typed::Bool(b) => json!(b),
        Typed::Int(s) => json!({ "int": s }),
        Typed::Float(s) => json!({ "float": s }),
        Typed::Date(s) => json!({ "date": s }),
        Typed::Str(s) => json!(s),
        Typed::Seq(v) => Json::Array(v.iter().map(typed_json).collect()),
        Typed::Map(m) => {
            json!({ "map": m.iter().map(|(k, v)| json!([k, typed_json(v)])).collect::<Vec<_>>() })
        }
        Typed::Alias(id) => json!({ "alias": id }),
    }
}

fn torture(root: &Path, opts: &[String]) -> R<bool> {
    let mut seed = 1u64;
    let mut nops = 8usize;
    let mut oracle: Option<std::fs::File> = None;
    let mut write = false;
    let mut it = opts.iter();
    while let Some(o) = it.next() {
        match o.as_str() {
            "--seed" => seed = it.next().ok_or("--seed N")?.parse()?,
            "--ops" => nops = it.next().ok_or("--ops N")?.parse()?,
            "--oracle" => oracle = Some(std::fs::File::create(it.next().ok_or("--oracle FILE")?)?),
            "--write" => write = true,
            other => return Err(format!("unknown option {other}").into()),
        }
    }
    let mut r = Rng(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1);
    let mut stats: BTreeMap<String, usize> = BTreeMap::new();
    let mut bugs = Vec::new();
    let mut files = 0;
    let mut changed_files = 0;
    for p in markdown_files(root) {
        let Ok(orig) = std::fs::read_to_string(&p) else {
            continue;
        };
        let rel = p.strip_prefix(root).unwrap_or(&p).display().to_string();
        if parse(&orig).is_err() {
            *stats
                .entry("files skipped (unparseable)".into())
                .or_default() += 1;
            continue;
        }
        files += 1;
        let mut doc = orig.clone();
        for _ in 0..nops {
            let entries = parse(&doc)
                .expect("still parses")
                .frontmatter
                .map(|f| f.entries)
                .unwrap_or_default();
            let op = random_op(&mut r, &entries);
            match edit(&doc, &op) {
                Ok(new) => {
                    if !local(&doc, &new, allowed_region(&doc, &op)) {
                        bugs.push(format!(
                            "{rel}: {op:?} changed text outside the property's region"
                        ));
                        *stats
                            .entry(format!("{:<12} BUG: non-local change", op_name(&op)))
                            .or_default() += 1;
                    } else {
                        *stats.entry(format!("{:<12} ok", op_name(&op))).or_default() += 1;
                    }
                    doc = new;
                }
                Err(e) => {
                    if let Error::Verification(m) = &e {
                        bugs.push(format!("{rel}: {op:?}: {m}"));
                    }
                    *stats
                        .entry(format!("{:<12} {}", op_name(&op), err_name(&e)))
                        .or_default() += 1;
                }
            }
        }
        if let Some(f) = oracle.as_mut() {
            use std::io::Write;
            for (stage, text) in [("before", &orig), ("after", &doc)] {
                let parsed = parse(text)?;
                let (yaml, typed) = match &parsed.frontmatter {
                    Some(fm) => (text[fm.yaml.clone()].to_string(), fm.typed()),
                    None => (String::new(), Typed::Map(vec![])),
                };
                writeln!(
                    f,
                    "{}",
                    json!({ "path": rel, "stage": stage, "yaml": yaml, "expected": typed_json(&typed) })
                )?;
            }
        }
        if doc != orig {
            changed_files += 1;
            if write {
                std::fs::write(&p, &doc)?;
            }
        }
    }
    println!(
        "files edited: {files} ({changed_files} changed{})",
        if write { ", written" } else { "" }
    );
    for (k, v) in &stats {
        println!("{v:>7}  {k}");
    }
    if bugs.is_empty() {
        println!("\nno verification failures");
        Ok(true)
    } else {
        println!("\n{} problems:", bugs.len());
        bugs.iter().take(40).for_each(|b| println!("  {b}"));
        Ok(false)
    }
}
