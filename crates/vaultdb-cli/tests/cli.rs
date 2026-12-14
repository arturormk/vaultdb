//! The `vaultdb` binary on a copy of a committed fixture.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn copy_dir(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.file_type().unwrap().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            std::fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn vaultdb(vault: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_vaultdb"))
        .arg("-C")
        .arg(vault)
        .args(args)
        .output()
        .unwrap()
}

fn json(o: &Output) -> serde_json::Value {
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    serde_json::from_slice(&o.stdout).unwrap()
}

#[test]
fn index_query_search_info() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault");
    let vault: PathBuf = std::env::temp_dir().join(format!("vaultdb-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&vault);
    copy_dir(&fixture, &vault);

    let r = json(&vaultdb(&vault, &["--format", "json", "index"]));
    assert_eq!(
        (
            r["files"].as_u64(),
            r["documents"].as_u64(),
            r["rebuilt"].as_bool()
        ),
        (Some(11), Some(9), Some(true))
    );
    assert!(vault.join(".vaultdb/index.sqlite").exists());

    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "query",
            "SELECT basename, status FROM documents WHERE type = 'project' ORDER BY basename",
        ],
    ));
    assert_eq!(
        r["rows"],
        serde_json::json!([{"basename": "Alpha", "status": "active"}, {"basename": "Beta", "status": "paused"}])
    );

    let o = vaultdb(
        &vault,
        &[
            "query",
            "SELECT path FROM links WHERE status = 'unresolved'",
        ],
    );
    let text = String::from_utf8(o.stdout).unwrap();
    assert!(
        text.contains("Home.md") && text.ends_with("1 row\n"),
        "{text}"
    );

    let o = vaultdb(
        &vault,
        &[
            "query",
            "--explain",
            "SELECT path FROM documents WHERE budget > 1000",
        ],
    );
    assert!(String::from_utf8(o.stdout).unwrap().contains("as_number("));

    let r = json(&vaultdb(
        &vault,
        &[
            "--format",
            "json",
            "search",
            "budget review",
            "-w",
            "type = 'project'",
        ],
    ));
    assert_eq!(r[0]["path"], "Projects/Alpha.md");
    assert_eq!(r[0]["heading"], "Risks");

    // No match: exit code 1. Errors: exit code 2, message on stderr, nothing written.
    assert_eq!(
        vaultdb(&vault, &["search", "zzzqqq"]).status.code(),
        Some(1)
    );
    let o = vaultdb(&vault, &["query", "DELETE FROM documents"]);
    assert_eq!(o.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&o.stderr).contains("only SELECT"));

    let r = json(&vaultdb(&vault, &["--format", "json", "info"]));
    assert_eq!(
        (
            r["documents"].as_i64(),
            r["conflict_copies"].as_i64(),
            r["unresolved_links"].as_i64()
        ),
        (Some(9), Some(1), Some(2))
    );

    std::fs::remove_dir_all(&vault).unwrap();
}
