//! write-lab: locking and safe-write experiments for VaultDB (spike 4).
//!
//!     write-lab editors [--dir D]                how programs save; does a lock stop them?
//!     write-lab observe <file> [--secs N]        watch an interactive editor save a file
//!     write-lab locks   [--dir D]                flock behaviour (contention, SIGKILL, rename)
//!     write-lab race    [--dir D] [--secs N] [--strategy S] [--writer W] [--ext-pause-us N]
//!                                                verified writes vs an external writer
//!     write-lab txn-crash [--dir D]              crash a transaction at every step, recover
//!     write-lab hash-bench <vault>               blake3 vs sha256 over a vault
//!     write-lab write-bench [--dir D]            latency of durable writes and transactions
//!
//! Linux only (renameat2, inotify). Everything runs in a scratch directory
//! (default: a temp dir) and never touches a vault unless given one.

mod cas;
mod fsx;
mod probe;
mod race;
mod txn;

use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use fsx::R;

struct Args {
    pos: Vec<String>,
    dir: PathBuf,
    secs: f64,
    strategy: Option<String>,
    writer: Option<String>,
    ext_pause_us: u64,
}

fn args() -> R<Args> {
    let mut a = Args {
        pos: vec![],
        dir: std::env::temp_dir().join(format!("write-lab-{}", std::process::id())),
        secs: 2.0,
        strategy: None,
        writer: None,
        ext_pause_us: 20_000,
    };
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        let mut val = || it.next().ok_or_else(|| format!("{x} needs a value"));
        match x.as_str() {
            "--dir" => a.dir = val()?.into(),
            "--secs" => a.secs = val()?.parse()?,
            "--strategy" => a.strategy = Some(val()?),
            "--writer" => a.writer = Some(val()?),
            "--ext-pause-us" => a.ext_pause_us = val()?.parse()?,
            _ => a.pos.push(x),
        }
    }
    Ok(a)
}

fn yes(b: bool) -> &'static str {
    if b { "yes" } else { "no" }
}

fn run() -> R<()> {
    let a = args()?;
    let cmd = a.pos.first().map(String::as_str).unwrap_or("");
    match cmd {
        "editors" => {
            println!(
                "| program | exit ok | how it saves | lock on file after | mode kept | events |"
            );
            println!("|---|---|---|---|---|---|");
            for s in probe::editors(&a.dir.join("editors"))? {
                println!(
                    "| {} | {}{} | {} | {} | {} | `{}` |",
                    s.name,
                    yes(s.ok),
                    if s.content_changed {
                        ""
                    } else {
                        " (unchanged!)"
                    },
                    s.how,
                    if s.lock_still_on_file {
                        "still on file"
                    } else {
                        "orphaned"
                    },
                    yes(s.mode_kept),
                    s.events
                );
                let _ = s.ms;
            }
        }
        "observe" => {
            let f = a.pos.get(1).ok_or("observe <file>")?;
            probe::observe(Path::new(f), a.secs as u64)?;
        }
        "locks" => {
            println!("exchange supported in {}: {}", a.dir.display(), {
                std::fs::create_dir_all(&a.dir)?;
                fsx::supports_exchange(&a.dir)
            });
            for (q, ans) in probe::locks(&a.dir.join("locks"))? {
                println!("- {q}: {ans}");
            }
        }
        "race" => {
            let ss: Vec<cas::Strategy> = match &a.strategy {
                Some(s) => vec![cas::Strategy::parse(s).ok_or("unknown strategy")?],
                None => cas::STRATEGIES.to_vec(),
            };
            let ws: Vec<race::Writer> = match &a.writer {
                Some(w) => vec![race::Writer::parse(w).ok_or("unknown writer")?],
                None => race::WRITERS.to_vec(),
            };
            println!(
                "| external writer | VaultDB strategy | ext saves | commits | conflicts | orphaned | preserved (window / late) | ext lines lost: preserved | **lost silently: lines (events)** |"
            );
            println!("|---|---|---|---|---|---|---|---|---|");
            for w in &ws {
                for s in &ss {
                    let t = race::run(
                        &a.dir.join("race"),
                        *s,
                        *w,
                        Duration::from_secs_f64(a.secs),
                        a.ext_pause_us,
                    )?;
                    println!(
                        "| {} | {} | {} | {} | {} | {} | {} / {} | {} | **{} ({})** |",
                        w.name(),
                        s.name(),
                        t.ext_writes,
                        t.commits,
                        t.conflicts,
                        t.orphaned,
                        t.displaced_preserved,
                        t.late_preserved,
                        t.lost_preserved,
                        t.lost_silent,
                        t.loss_events
                    );
                }
            }
        }
        "txn-crash" => {
            let vault = a.dir.join("txn");
            let exe = std::env::current_exe()?;
            println!("| crash after step | state after recovery | recovery |");
            println!("|---|---|---|");
            for k in 1.. {
                let st = Command::new(&exe)
                    .arg("txn-child")
                    .arg(&vault)
                    .arg(k.to_string())
                    .output()?;
                let step = String::from_utf8_lossy(&st.stdout)
                    .lines()
                    .last()
                    .unwrap_or("")
                    .to_string();
                if st.status.success() {
                    println!("| (none: completed) | {} | — |", txn::fixture_state(&vault));
                    break;
                }
                let r = txn::recover(&vault)?;
                println!(
                    "| {} | {} | {r:?} |",
                    step.trim_start_matches("step "),
                    txn::fixture_state(&vault)
                );
            }
            // An external edit between "prepared" and the swaps.
            let ops = txn::fixture(&vault)?;
            let b = vault.join("b.md");
            let out = txn::commit(&vault, ops, &mut |s| {
                if s == "prepared" {
                    std::fs::write(&b, "B edited externally\n").unwrap();
                }
            })?;
            println!("\nexternal edit of b.md after prepare: {out:?}");
            println!("state: {}", txn::fixture_state(&vault));
            println!("b.md = {:?}", std::fs::read_to_string(&b)?);
        }
        "txn-child" => {
            // Internal: run the fixture transaction, abort at the k-th step.
            let vault = PathBuf::from(a.pos.get(1).ok_or("vault")?);
            let k: usize = a.pos.get(2).ok_or("k")?.parse()?;
            let ops = txn::fixture(&vault)?;
            let mut n = 0;
            txn::commit(&vault, ops, &mut |s| {
                n += 1;
                if n == k {
                    use std::io::Write;
                    println!("step {s}");
                    std::io::stdout().flush().unwrap();
                    std::process::abort();
                }
            })?;
        }
        "hold-lock" => probe::hold_lock(
            Path::new(a.pos.get(1).ok_or("path")?),
            a.pos.get(2).ok_or("secs")?.parse()?,
        )?,
        "fcntl-try" => probe::fcntl_try(Path::new(a.pos.get(1).ok_or("path")?))?,
        "write-bench" => {
            // Latency of durable writes: single-file verify-exchange, and the
            // 5-file fixture transaction (fsyncs: temps, dirs, journal x3).
            let dir = a.dir.join("bench");
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir)?;
            let p = dir.join("note.md");
            std::fs::write(&p, "counter: 0\n")?;
            let med = |mut v: Vec<Duration>| {
                v.sort();
                (v[v.len() / 2], v[v.len() * 9 / 10])
            };
            let mut single = Vec::new();
            for k in 0..100 {
                let (_, r) = fsx::read_rev(&p)?.ok_or("missing")?;
                let t = std::time::Instant::now();
                match cas::write_verified(
                    &p,
                    &r,
                    format!("counter: {k}\n").as_bytes(),
                    cas::Strategy::VerifyExchange,
                )? {
                    cas::Outcome::Committed(Some(d)) => {
                        d.finish()?;
                    }
                    _ => return Err("unexpected outcome".into()),
                }
                single.push(t.elapsed());
            }
            let mut txns = Vec::new();
            for _ in 0..30 {
                let ops = txn::fixture(&dir.join("txn"))?;
                let t = std::time::Instant::now();
                txn::commit(&dir.join("txn"), ops, &mut |_| {})?;
                txns.push(t.elapsed());
            }
            let (s50, s90) = med(single);
            let (t50, t90) = med(txns);
            println!("single-file verify-exchange write: median {s50:.2?}, p90 {s90:.2?}");
            println!("5-file transaction:                median {t50:.2?}, p90 {t90:.2?}");
        }
        "hash-bench" => probe::hash_bench(Path::new(a.pos.get(1).ok_or("hash-bench <vault>")?))?,
        _ => return Err(
            "usage: write-lab editors|observe|locks|race|txn-crash|hash-bench (see source header)"
                .into(),
        ),
    }
    Ok(())
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("error: {e}");
            ExitCode::FAILURE
        }
    }
}
