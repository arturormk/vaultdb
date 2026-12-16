//! The watcher keeps the index current while other programs change the vault
//! (acceptance test 36.5), and stays quiet when nothing changes.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use vaultdb_server::{Handle, Log, Options, ServeOptions, WatchOptions};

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

#[derive(Clone, Default)]
struct Buf(Arc<Mutex<Vec<u8>>>);
impl Write for Buf {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Buf {
    fn take(&self) -> String {
        String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
    }
}

fn rows(h: &Handle, sql: &str) -> Value {
    let sql = sql.to_string();
    json!(
        h.call_blocking(move |v| v.query(&sql, 100).unwrap().rows)
            .unwrap()
    )
}

/// Wait until a query returns `want` (the watcher works asynchronously).
fn eventually(h: &Handle, sql: &str, want: Value) {
    let start = Instant::now();
    loop {
        let got = rows(h, sql);
        if got == want {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "{sql}: still {got}, want {want}"
        );
        std::thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn external_changes_reach_the_index() {
    let dir: PathBuf = std::env::temp_dir().join(format!("vaultdb-watch-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    copy_dir(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures/links-vault"),
        &dir,
    );
    let buf = Buf::default();
    let log = Log::new(Box::new(buf.clone()));
    let opts = ServeOptions {
        vault: Options::default(),
        watch: Some(WatchOptions {
            quiet: Duration::from_millis(50),
            max_delay: Duration::from_millis(500),
            periodic: Duration::from_secs(3600),
        }),
    };
    let h = vaultdb_server::start(&dir, opts, &log).unwrap();
    assert!(buf.take().contains("[watch] watching 6 directories"));

    // An editor saves in place; another replaces the file (rename).
    std::fs::write(dir.join("Projects/Beta.md"), "---\nstatus: edited\n---\n").unwrap();
    eventually(
        &h,
        "SELECT status FROM documents WHERE basename = 'Beta'",
        json!([["edited"]]),
    );
    std::fs::write(
        dir.join("Projects/.Alpha.md.swp"),
        "---\nstatus: swapped\n---\n",
    )
    .unwrap();
    std::fs::rename(
        dir.join("Projects/.Alpha.md.swp"),
        dir.join("Projects/Alpha.md"),
    )
    .unwrap();
    eventually(
        &h,
        "SELECT status FROM documents WHERE basename = 'Alpha'",
        json!([["swapped"]]),
    );

    // A new folder with a note written into it at once (before any watch on it).
    std::fs::create_dir_all(dir.join("New/Deep")).unwrap();
    std::fs::write(dir.join("New/Deep/Fresh.md"), "fresh [[Home]]\n").unwrap();
    eventually(
        &h,
        "SELECT resolved FROM links WHERE path = 'New/Deep/Fresh.md'",
        json!([["Home.md"]]),
    );
    // …and a note added to it later is seen too (the folder is watched now).
    std::fs::write(dir.join("New/Deep/Later.md"), "later\n").unwrap();
    eventually(
        &h,
        "SELECT count(*) FROM documents WHERE folder = 'New/Deep'",
        json!([[2]]),
    );

    // Deleting and moving.
    std::fs::remove_file(dir.join("People/Ana.md")).unwrap();
    eventually(
        &h,
        "SELECT count(*) FROM documents WHERE basename = 'Ana'",
        json!([[0]]),
    );
    eventually(
        &h,
        "SELECT DISTINCT status FROM links WHERE target = 'Ana'",
        json!([["unresolved"]]),
    );
    std::fs::rename(dir.join("New"), dir.join("Moved")).unwrap();
    eventually(
        &h,
        "SELECT path FROM documents WHERE basename = 'Later'",
        json!([["Moved/Deep/Later.md"]]),
    );

    // A note moved to another folder, then a whole folder deleted.
    std::fs::rename(
        dir.join("Moved/Deep/Later.md"),
        dir.join("Projects/Later.md"),
    )
    .unwrap();
    eventually(
        &h,
        "SELECT path FROM documents WHERE basename = 'Later'",
        json!([["Projects/Later.md"]]),
    );
    std::fs::remove_dir_all(dir.join("Moved")).unwrap();
    eventually(
        &h,
        "SELECT count(*) FROM files WHERE path LIKE 'Moved/%'",
        json!([[0]]),
    );

    // Hidden folders that are not included are not watched nor indexed.
    std::fs::create_dir_all(dir.join(".cache")).unwrap();
    std::fs::write(dir.join(".cache/x.md"), "hidden\n").unwrap();
    std::fs::write(dir.join("Visible.md"), "visible\n").unwrap();
    eventually(
        &h,
        "SELECT count(*) FROM documents WHERE basename = 'Visible'",
        json!([[1]]),
    );
    assert_eq!(
        rows(&h, "SELECT count(*) FROM files WHERE path LIKE '.cache/%'"),
        json!([[0]])
    );

    // Quiet vault, and VaultDB's own writes: no further syncs do any work.
    std::thread::sleep(Duration::from_millis(300));
    buf.take();
    h.call_blocking(|v| v.create("ByEngine.md", "x\n").unwrap())
        .unwrap();
    std::thread::sleep(Duration::from_millis(400));
    let log = buf.take();
    assert!(!log.contains("synced"), "{log}");

    std::fs::remove_dir_all(&dir).unwrap();
}
