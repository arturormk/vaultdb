//! Probes: how real programs save a file, and what OS locks do about it.

use std::fs::{File, OpenOptions};
use std::io::{BufRead, BufReader};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::fsx::{self, R};

/// Programs that save `note.md`. `{f}` is replaced by the file path.
pub const WRITERS: &[(&str, &str)] = &[
    (
        "vim (defaults)",
        r#"vim -u NONE -N -i NONE -es -c 'call append(line("$"), "edit")' -c wq {f}"#,
    ),
    (
        "vim backupcopy=yes",
        r#"vim -u NONE -N -i NONE -es -c 'set backupcopy=yes' -c 'call append(line("$"), "edit")' -c wq {f}"#,
    ),
    (
        "nvim (defaults)",
        r#"nvim --clean --headless -c 'call append(line("$"), "edit")' -c wq {f}"#,
    ),
    ("sed -i", "sed -i 's/line1/line1 edited/' {f}"),
    ("perl -pi", "perl -pi -e 's/line1/line1 edited/' {f}"),
    (
        "python open('w')",
        r#"python3 -c 'import sys; p=sys.argv[1]; s=open(p).read(); open(p,"w").write(s+"edit\n")' {f}"#,
    ),
    (
        "python os.replace",
        r#"python3 -c 'import sys,os; p=sys.argv[1]; s=open(p).read(); open(p+".t","w").write(s+"edit\n"); os.replace(p+".t",p)' {f}"#,
    ),
    (
        "node fs.writeFile",
        r#"node -e 'const fs=require("fs"),p=process.argv[1]; fs.writeFileSync(p, fs.readFileSync(p,"utf8")+"edit\n")' {f}"#,
    ),
    ("shell >>", "echo edit >> {f}"),
    (
        "cp",
        "printf 'line1\\ncopied\\n' > {f}.src && cp {f}.src {f} && rm {f}.src",
    ),
    (
        "rsync",
        "printf 'line1\\nsynced\\n' > {f}.src && rsync {f}.src {f} && rm {f}.src",
    ),
    ("git checkout", "git -C {d} checkout -q -- note.md"),
];

pub struct Saved {
    pub name: String,
    pub ok: bool,
    pub ms: u128,
    pub how: &'static str,
    pub content_changed: bool,
    pub lock_still_on_file: bool,
    pub mode_kept: bool,
    pub events: String,
}

fn classify(before_ino: u64, after_ino: Option<u64>, events: &[(String, String)]) -> &'static str {
    match after_ino {
        None => "deleted",
        Some(i) if i == before_ino => "in place",
        Some(_) => {
            if events
                .iter()
                .any(|(e, n)| e == "moved_to" && n == "note.md")
            {
                "replaced (rename over)"
            } else if events
                .iter()
                .any(|(e, n)| e == "moved_from" && n == "note.md")
            {
                "replaced (old renamed to backup, new file)"
            } else {
                "replaced (delete + create)"
            }
        }
    }
}

pub fn editors(dir: &Path) -> R<Vec<Saved>> {
    let mut out = Vec::new();
    for (name, cmd) in WRITERS {
        let _ = std::fs::remove_dir_all(dir);
        std::fs::create_dir_all(dir)?;
        let f = dir.join("note.md");
        std::fs::write(&f, "line1\n")?;
        if name.starts_with("git") {
            let git = |a: &[&str]| {
                Command::new("git")
                    .arg("-C")
                    .arg(dir)
                    .args(a)
                    .stdout(Stdio::null())
                    .status()
            };
            git(&["init", "-q"])?;
            git(&["add", "note.md"])?;
            git(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-qm",
                "x",
            ])?;
            std::fs::write(&f, "line1\nlocal edit\n")?;
        }
        std::fs::set_permissions(&f, std::fs::Permissions::from_mode(0o640))?;
        let before = std::fs::read(&f)?;
        let ino = fsx::ino(&f)?;
        // Hold an exclusive lock on the document while the program saves it.
        let held = File::open(&f)?;
        held.lock()?;
        let w = fsx::Watch::new(dir)?;
        let sh = cmd
            .replace("{f}", &f.to_string_lossy())
            .replace("{d}", &dir.to_string_lossy());
        let t = Instant::now();
        let status = Command::new("sh")
            .arg("-c")
            .arg(&sh)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()?;
        let ms = t.elapsed().as_millis();
        std::thread::sleep(Duration::from_millis(50));
        let ev: Vec<(String, String)> = w
            .drain()
            .into_iter()
            .filter(|(e, n)| e != "open" && !n.starts_with(".git") && !n.is_empty())
            .collect();
        let after_ino = fsx::ino(&f).ok();
        out.push(Saved {
            name: name.to_string(),
            ok: status.success(),
            ms,
            how: classify(ino, after_ino, &ev),
            content_changed: std::fs::read(&f).ok().as_deref() != Some(&before[..]),
            lock_still_on_file: after_ino == Some(held.metadata()?.ino()),
            mode_kept: std::fs::metadata(&f)
                .map(|m| m.mode() & 0o777 == 0o640)
                .unwrap_or(false),
            events: fsx::summarize(&ev),
        });
    }
    Ok(out)
}

/// Watch a file being saved by an interactive program (VS Code, Obsidian…)
/// while holding a lock on it. Prints each save as it happens.
pub fn observe(file: &Path, secs: u64) -> R<()> {
    let dir = fsx::parent(file).to_path_buf();
    let name = file
        .file_name()
        .ok_or("no file name")?
        .to_string_lossy()
        .into_owned();
    let held = File::open(file)?;
    held.lock()?;
    let w = fsx::Watch::new(&dir)?;
    let mut ino = fsx::ino(file)?;
    println!(
        "watching {} (inode {ino}, locked) for {secs}s — save it in the editor now",
        file.display()
    );
    let t0 = Instant::now();
    let mut batch: Vec<(String, String)> = Vec::new();
    let mut quiet = Instant::now();
    while t0.elapsed() < Duration::from_secs(secs) {
        let ev = w.drain();
        if ev.is_empty() {
            if !batch.is_empty() && quiet.elapsed() > Duration::from_millis(300) {
                let now = fsx::ino(file).ok();
                let touches: Vec<_> = batch.iter().filter(|(e, _)| e != "open").cloned().collect();
                if touches.iter().any(|(_, n)| *n == name) {
                    println!(
                        "[{:6.2}s] {}  | lock on file: {} | {}",
                        t0.elapsed().as_secs_f64(),
                        classify(ino, now, &touches),
                        if now == Some(held.metadata()?.ino()) {
                            "still effective"
                        } else {
                            "orphaned"
                        },
                        fsx::summarize(&touches)
                    );
                }
                if let Some(n) = now {
                    ino = n;
                }
                batch.clear();
            }
            std::thread::sleep(Duration::from_millis(20));
        } else {
            batch.extend(ev);
            quiet = Instant::now();
        }
    }
    Ok(())
}

// ------------------------------------------------------------------ locks

fn spawn_self(args: &[&str]) -> R<std::process::Child> {
    Ok(Command::new(std::env::current_exe()?)
        .args(args)
        .stdout(Stdio::piped())
        .spawn()?)
}

fn wait_line(c: &mut std::process::Child) -> R<String> {
    let mut l = String::new();
    BufReader::new(c.stdout.as_mut().ok_or("no stdout")?).read_line(&mut l)?;
    Ok(l.trim().to_string())
}

fn try_lock(p: &Path) -> R<bool> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(p)?;
    Ok(f.try_lock().is_ok())
}

/// Lock experiments; returns (question, answer) rows.
pub fn locks(dir: &Path) -> R<Vec<(String, String)>> {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir)?;
    let lock = dir.join("write.lock");
    let mut rows = Vec::new();
    let mut row = |q: &str, a: String| rows.push((q.to_string(), a));

    // 1. Another process holds the lock.
    let mut c = spawn_self(&["hold-lock", &lock.to_string_lossy(), "30"])?;
    wait_line(&mut c)?;
    row(
        "flock held by another process: try_lock here",
        if try_lock(&lock)? {
            "acquired (!)"
        } else {
            "WouldBlock"
        }
        .into(),
    );

    // 2. Holder killed with SIGKILL.
    c.kill()?;
    c.wait()?;
    let t = Instant::now();
    let got = try_lock(&lock)?;
    row(
        "holder killed with SIGKILL: try_lock immediately after",
        format!(
            "{} after {:?}",
            if got { "acquired" } else { "still blocked" },
            t.elapsed()
        ),
    );

    // 3. Same process, two opens of the lock file.
    let a = OpenOptions::new().write(true).open(&lock)?;
    a.lock()?;
    row(
        "same process, second open of the lock file",
        if try_lock(&lock)? {
            "acquired (!)"
        } else {
            "WouldBlock (lock is per open file)"
        }
        .into(),
    );
    drop(a);

    // 4. POSIX fcntl lock vs flock.
    let mut c = spawn_self(&["hold-lock", &lock.to_string_lossy(), "30"])?;
    wait_line(&mut c)?;
    let mut f = spawn_self(&["fcntl-try", &lock.to_string_lossy()])?;
    row(
        "flock held elsewhere: fcntl(F_SETLK) write lock",
        wait_line(&mut f)?,
    );
    f.wait()?;
    c.kill()?;
    c.wait()?;

    // 5. Lock a document, then a program replaces it by rename.
    let doc = dir.join("note.md");
    std::fs::write(&doc, "x\n")?;
    let mut c = spawn_self(&["hold-lock", &doc.to_string_lossy(), "30"])?;
    wait_line(&mut c)?;
    let tmp = dir.join("note.md.new");
    std::fs::write(&tmp, "y\n")?;
    std::fs::rename(&tmp, &doc)?;
    row(
        "document locked elsewhere, then replaced by rename: try_lock on path",
        if try_lock(&doc)? {
            "acquired: the lock stayed on the old inode".into()
        } else {
            "WouldBlock".into()
        },
    );
    // 6. Writes ignore the lock.
    std::fs::write(&doc, "z\n").map(|_| ()).unwrap_or(());
    row(
        "document locked elsewhere: plain write by this process",
        "succeeds (advisory)".into(),
    );
    c.kill()?;
    c.wait()?;
    Ok(rows)
}

pub fn hold_lock(path: &Path, secs: u64) -> R<()> {
    let f = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)?;
    f.lock()?;
    println!("locked");
    std::thread::sleep(Duration::from_secs(secs));
    Ok(())
}

pub fn fcntl_try(path: &Path) -> R<()> {
    use std::os::fd::AsRawFd;
    let f = OpenOptions::new().write(true).open(path)?;
    let mut fl: libc::flock = unsafe { std::mem::zeroed() };
    fl.l_type = libc::F_WRLCK as _;
    fl.l_whence = libc::SEEK_SET as _;
    // SAFETY: valid fd and flock struct.
    let r = unsafe { libc::fcntl(f.as_raw_fd(), libc::F_SETLK, &fl) };
    println!(
        "{}",
        if r == 0 {
            "acquired: flock and fcntl locks do not see each other"
        } else {
            "blocked"
        }
    );
    Ok(())
}

// --------------------------------------------------------------- hashing

pub fn hash_bench(vault: &Path) -> R<()> {
    let mut files: Vec<PathBuf> = Vec::new();
    let mut stack = vec![vault.to_path_buf()];
    while let Some(d) = stack.pop() {
        for e in std::fs::read_dir(&d)?.flatten() {
            let ft = e.file_type()?;
            if ft.is_dir() {
                stack.push(e.path());
            } else if ft.is_file() {
                files.push(e.path());
            }
        }
    }
    for (label, md_only) in [("markdown", true), ("all files", false)] {
        let set: Vec<&PathBuf> = files
            .iter()
            .filter(|p| !md_only || p.extension().is_some_and(|x| x == "md"))
            .collect();
        let t = Instant::now();
        for p in &set {
            std::fs::metadata(p)?;
        }
        let stat = t.elapsed();
        let (mut bytes, mut read, mut b3, mut sha) =
            (0u64, Duration::ZERO, Duration::ZERO, Duration::ZERO);
        for p in &set {
            let t = Instant::now();
            let buf = std::fs::read(p)?;
            read += t.elapsed();
            bytes += buf.len() as u64;
            let t = Instant::now();
            std::hint::black_box(blake3::hash(&buf));
            b3 += t.elapsed();
            let t = Instant::now();
            use sha2::Digest;
            std::hint::black_box(sha2::Sha256::digest(&buf));
            sha += t.elapsed();
        }
        let mb = bytes as f64 / 1e6;
        println!(
            "{label:9}: {} files, {mb:.1} MB | stat all {stat:.2?} | read {read:.2?} | blake3 {b3:.2?} ({:.0} MB/s) | sha256 {sha:.2?} ({:.0} MB/s)",
            set.len(),
            mb / b3.as_secs_f64(),
            mb / sha.as_secs_f64()
        );
    }
    Ok(())
}
