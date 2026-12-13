//! Randomized edits over the committed fixture vault must never fail verification.

use std::process::Command;

#[test]
fn torture_fixture_vault() {
    let vault = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../tests/fixtures/frontmatter-vault"
    );
    for seed in 1..=50 {
        let out = Command::new(env!("CARGO_BIN_EXE_fm-lab"))
            .args(["torture", vault, "--seed", &seed.to_string(), "--ops", "25"])
            .output()
            .expect("run fm-lab");
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(
            out.status.success() && stdout.contains("no verification failures"),
            "seed {seed}:\n{stdout}"
        );
    }
}
