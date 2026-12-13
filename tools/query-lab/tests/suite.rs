//! The query suite must run without errors (and, with `--features duckdb`, both
//! engines must agree) on the fixture vault and on a small generated inventory.

use std::process::Command;

fn run(args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_query-lab"))
        .args(args)
        .output()
        .expect("run query-lab");
    let stdout = String::from_utf8_lossy(&out.stdout).into_owned();
    assert!(
        out.status.success(),
        "query-lab {args:?} failed:\n{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    stdout
}

#[test]
fn suite_on_fixture_vault() {
    let vault = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/frontmatter-vault"
    );
    run(&["suite", vault]);
}

#[test]
fn suite_on_generated_inventory() {
    let dir = std::env::temp_dir().join(format!("query-lab-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    run(&[
        "generate",
        dir.to_str().unwrap(),
        "--docs",
        "300",
        "--seed",
        "7",
    ]);
    let out = run(&["suite", dir.to_str().unwrap()]);
    // Spot checks of late typing on generated data.
    assert!(out.contains("✓ failed conversions"), "{out}");
    assert!(
        out.contains("      two | "),
        "non-numeric quantities are reported:\n{out}"
    );
    assert!(
        out.contains("      missing | ") && out.contains("      null | "),
        "missing vs null:\n{out}"
    );
    let _ = std::fs::remove_dir_all(&dir);
}
