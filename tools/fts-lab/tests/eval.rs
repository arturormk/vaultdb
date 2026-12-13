//! Runs the judged queries on the committed fixture vault. The custom FTS5
//! tokenizer and Tantivy must pass all of them; the built-in tokenizers have
//! known gaps (plain: no stemming; porter: precision, prefixes, typos).

use std::process::Command;

#[test]
fn judged_queries_on_fixture_vault() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
    let out = Command::new(env!("CARGO_BIN_EXE_fts-lab"))
        .args([
            "eval",
            "tests/fixtures/search-vault",
            "tools/fts-lab/queries/fixtures.tsv",
        ])
        .current_dir(root)
        .output()
        .expect("run fts-lab");
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{stdout}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let header = stdout.lines().next().unwrap();
    let passed = stdout
        .lines()
        .find(|l| l.starts_with("passed"))
        .expect("summary line");
    let engines: Vec<&str> = header.split_whitespace().skip(2).collect();
    let scores: Vec<&str> = passed.split_whitespace().skip(1).collect();
    let total = stdout.lines().count() - 2;
    for (e, s) in engines.iter().zip(&scores) {
        let n: usize = s.split('/').next().unwrap().parse().unwrap();
        match *e {
            "vaultdb" | "tantivy" => assert_eq!(n, total, "{e} must pass every query:\n{stdout}"),
            _ => assert!(
                n < total,
                "{e} unexpectedly passed everything; update the expectations:\n{stdout}"
            ),
        }
    }
}
