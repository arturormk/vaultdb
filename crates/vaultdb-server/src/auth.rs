//! The HTTP server's token (§27). Loopback alone does not keep other local
//! users and programs out, so every HTTP request must carry
//! `Authorization: Bearer <token>`. The token lives in
//! `<vault>/.vaultdb/server.token`, readable only by its owner, and is reused
//! across restarts so a configured client keeps working; rotating it replaces
//! it. MCP over stdio needs no token: only the process that started the server
//! can talk to it.

use std::fs::OpenOptions;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

pub const TOKEN_FILE: &str = "server.token";
/// The key that signs links to files (D25): separate from the token, so a
/// link never reveals it, and rotated with it.
pub const LINK_KEY_FILE: &str = "link.key";

/// 32 random bytes as hex.
fn generate() -> io::Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| io::Error::other(e.to_string()))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

fn refuse_symlink(p: &Path) -> io::Result<()> {
    match std::fs::symlink_metadata(p) {
        Ok(m) if m.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("{} is a symbolic link", p.display()),
        )),
        _ => Ok(()),
    }
}

fn open_options() -> OpenOptions {
    let mut o = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        o.custom_flags(libc::O_NOFOLLOW).mode(0o600);
    }
    o
}

/// Is an existing token file private (unix: a regular file of ours, mode 0600)?
#[cfg(unix)]
fn private(m: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    m.is_file() && m.uid() == uid && m.mode() & 0o077 == 0
}

#[cfg(not(unix))]
fn private(m: &std::fs::Metadata) -> bool {
    m.is_file()
}

/// The vault's server token: the existing one, or a new one (also when
/// `rotate`, or when the existing file is not private or not a valid token).
/// Returns the token and the file holding it.
pub fn load_or_create(vault_root: &Path, rotate: bool) -> io::Result<(String, PathBuf)> {
    load_or_create_secret(vault_root, TOKEN_FILE, rotate)
}

/// The key that signs links to files: the existing one, or a new one (also
/// when `rotate`, which revokes every link made with the old key).
pub fn link_key(vault_root: &Path, rotate: bool) -> io::Result<[u8; 32]> {
    let (hex, _) = load_or_create_secret(vault_root, LINK_KEY_FILE, rotate)?;
    let mut key = [0u8; 32];
    for (i, b) in key.iter_mut().enumerate() {
        *b = u8::from_str_radix(&hex[2 * i..2 * i + 2], 16).map_err(io::Error::other)?;
    }
    Ok(key)
}

/// A private file in `.vaultdb/` holding 32 random bytes as hex.
fn load_or_create_secret(
    vault_root: &Path,
    name: &str,
    rotate: bool,
) -> io::Result<(String, PathBuf)> {
    let dir = vault_root.join(".vaultdb");
    refuse_symlink(&dir)?;
    std::fs::create_dir_all(&dir)?;
    let path = dir.join(name);
    refuse_symlink(&path)?;
    if !rotate
        && let Ok(m) = std::fs::symlink_metadata(&path)
        && private(&m)
    {
        let mut s = String::new();
        open_options()
            .read(true)
            .open(&path)?
            .read_to_string(&mut s)?;
        let t = s.trim();
        if t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit()) {
            return Ok((t.to_string(), path));
        }
    }
    let token = generate()?;
    // Write a private temp beside it, then rename over: never a moment where
    // the file exists with a partial token or wider permissions.
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = open_options().write(true).create_new(true).open(&tmp)?;
    f.write_all(token.as_bytes())?;
    f.write_all(b"\n")?;
    f.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    Ok((token, path))
}

/// Quote `s` for a POSIX shell, when it needs it.
fn shell_quote(s: &str) -> String {
    let safe = |c: char| c.is_ascii_alphanumeric() || "/._-+:@%,=~".contains(c);
    if !s.is_empty() && s.chars().all(safe) {
        s.to_string()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// How to register the HTTP server with Claude Code and with Codex. The
/// commands read the token from its file, so the token itself never appears
/// in a log.
pub fn client_help(mcp_url: &str, token_file: &Path) -> [String; 2] {
    let token = format!("\"$(cat {})\"", shell_quote(&token_file.to_string_lossy()));
    [
        format!(
            "Claude Code: claude mcp add --transport http vaultdb {mcp_url} --header \"Authorization: Bearer $(cat {})\"",
            shell_quote(&token_file.to_string_lossy())
        ),
        format!(
            "Codex: codex mcp add vaultdb --url {mcp_url} --bearer-token-env-var VAULTDB_TOKEN, then start codex with VAULTDB_TOKEN={token}"
        ),
    ]
}

/// Constant-time check of an `Authorization` header value.
pub fn check(header: Option<&str>, token: &str) -> bool {
    let Some(given) = header.and_then(|h| h.strip_prefix("Bearer ")) else {
        return false;
    };
    let (a, b) = (given.trim().as_bytes(), token.as_bytes());
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("vaultdb-token-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn created_private_reused_and_rotated() {
        let d = dir("life");
        let (t1, p) = load_or_create(&d, false).unwrap();
        assert_eq!(t1.len(), 64);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        assert_eq!(load_or_create(&d, false).unwrap().0, t1);
        let (t2, _) = load_or_create(&d, true).unwrap();
        assert_ne!(t2, t1);
        // A readable-by-others or corrupt file is replaced, not trusted.
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o644)).unwrap();
            let (t3, _) = load_or_create(&d, false).unwrap();
            assert_ne!(t3, t2);
            assert_eq!(
                std::fs::metadata(&p).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        std::fs::write(&p, "short").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
        }
        assert_eq!(load_or_create(&d, false).unwrap().0.len(), 64);
        assert_eq!(
            std::fs::read_dir(d.join(".vaultdb")).unwrap().count(),
            1,
            "no temp left"
        );
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_are_refused() {
        let d = dir("link");
        std::fs::create_dir_all(d.join(".vaultdb")).unwrap();
        std::os::unix::fs::symlink(d.join("elsewhere"), d.join(".vaultdb").join(TOKEN_FILE))
            .unwrap();
        assert!(load_or_create(&d, false).is_err());
        assert!(!d.join("elsewhere").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }

    #[test]
    fn client_help_reads_the_token_file() {
        let url = "http://127.0.0.1:8765/mcp";
        let [claude, codex] = client_help(url, Path::new("/home/a/Notes/.vaultdb/server.token"));
        assert_eq!(
            claude,
            "Claude Code: claude mcp add --transport http vaultdb http://127.0.0.1:8765/mcp \
             --header \"Authorization: Bearer $(cat /home/a/Notes/.vaultdb/server.token)\""
        );
        assert_eq!(
            codex,
            "Codex: codex mcp add vaultdb --url http://127.0.0.1:8765/mcp --bearer-token-env-var \
             VAULTDB_TOKEN, then start codex with VAULTDB_TOKEN=\"$(cat /home/a/Notes/.vaultdb/server.token)\""
        );
        // Paths with spaces or quotes stay one shell word.
        let [claude, _] = client_help(url, Path::new("/home/a/My Vault's/.vaultdb/server.token"));
        assert!(
            claude.ends_with(r#"$(cat '/home/a/My Vault'\''s/.vaultdb/server.token')""#),
            "{claude}"
        );
    }

    #[test]
    fn header_check() {
        let t = "ab".repeat(32);
        assert!(check(Some(&format!("Bearer {t}")), &t));
        assert!(!check(Some(&format!("Bearer {}", "cd".repeat(32))), &t));
        assert!(!check(Some(&t), &t));
        assert!(!check(Some("Bearer "), &t));
        assert!(!check(None, &t));
    }
}
