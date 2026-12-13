//! Deterministic checks of spike 4's conclusions. Timing-dependent experiments
//! (`race`) and those needing installed editors (`editors`) are not run here.

use std::process::Command;

fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_write-lab"))
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8(out.stdout).unwrap()
}

fn scratch(name: &str) -> String {
    let d = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
    let _ = std::fs::remove_dir_all(&d);
    d.to_string_lossy().into_owned()
}

#[test]
fn transaction_recovers_from_a_crash_at_every_step() {
    let out = run(&["txn-crash", "--dir", &scratch("txn-crash")]);
    let rows: Vec<&str> = out
        .lines()
        .filter(|l| l.starts_with("| ") && !l.starts_with("| crash"))
        .collect();
    assert!(rows.len() > 15, "too few crash points:\n{out}");
    let mut committed = false;
    for r in &rows {
        let cells: Vec<&str> = r.split('|').map(str::trim).collect();
        let (step, state) = (cells[1], cells[2]);
        committed |= step == "committed";
        let want = if committed || step.starts_with("(none") {
            "new"
        } else {
            "old"
        };
        assert_eq!(state, want, "after crash at {step:?}:\n{out}");
        assert!(
            !r.contains("unresolved: [\""),
            "unresolved files after {step:?}:\n{out}"
        );
    }
    // External edit before the swaps: rolled back, edit kept, proposal kept.
    assert!(
        out.contains("Conflict { path: \"b.md\", copy: Some("),
        "{out}"
    );
    assert!(out.contains("b.md = \"B edited externally\\n\""), "{out}");
    assert!(
        out.contains("MIXED old=[true, false, true, true, true]"),
        "{out}"
    );
}

#[test]
fn flock_semantics() {
    let out = run(&["locks", "--dir", &scratch("locks")]);
    for want in [
        "exchange supported",
        "flock held by another process: try_lock here: WouldBlock",
        "holder killed with SIGKILL: try_lock immediately after: acquired",
        "same process, second open of the lock file: WouldBlock",
        "fcntl(F_SETLK) write lock: acquired",
        "replaced by rename: try_lock on path: acquired",
    ] {
        assert!(out.contains(want), "missing {want:?} in:\n{out}");
    }
}
