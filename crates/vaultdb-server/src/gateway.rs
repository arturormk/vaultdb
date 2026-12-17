//! Serving behind LoginProxy (D38). LoginProxy authenticates people (browser
//! sessions) and agents (its access tokens), removes its credentials, and
//! forwards each request with the identity in `X-Auth-*` headers. VaultDB
//! may believe those headers only if nobody else can send them, so this
//! listener is a Unix socket that only LoginProxy can reach: mode 0660, with
//! LoginProxy given access through the socket's group or its directory. The
//! loopback listener keeps its bearer token for local agents and programs.

use std::io;
use std::path::{Path, PathBuf};

/// Who LoginProxy says sent a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Identity {
    /// The user's UUID: stable for the account's lifetime, never reused.
    pub user: String,
    /// `session` (browser) or `access_token`.
    pub credential: String,
}

/// Why a forwarded request's identity headers were not accepted.
#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// No identity: LoginProxy let an anonymous request through.
    Anonymous,
    /// Present but malformed or repeated: never guessed at.
    Malformed(&'static str),
}

const USER: &str = "x-auth-user-id";
const CREDENTIAL: &str = "x-auth-credential";

/// The identity in LoginProxy's headers. The user ID must be one UUID and
/// the credential `session` or `access_token`; anything else is refused
/// rather than partly trusted.
pub fn identity(h: &axum::http::HeaderMap) -> Result<Identity, Refused> {
    let one = |name: &'static str| -> Result<Option<&str>, Refused> {
        let mut vals = h.get_all(name).iter();
        let Some(v) = vals.next() else {
            return Ok(None);
        };
        if vals.next().is_some() {
            return Err(Refused::Malformed(name));
        }
        v.to_str().map(Some).map_err(|_| Refused::Malformed(name))
    };
    let user = one(USER)?;
    let credential = one(CREDENTIAL)?;
    let Some(user) = user else {
        return match credential {
            None => Err(Refused::Anonymous),
            Some(_) => Err(Refused::Malformed(USER)),
        };
    };
    if !is_uuid(user) {
        return Err(Refused::Malformed(USER));
    }
    match credential {
        Some(c @ ("session" | "access_token")) => Ok(Identity {
            user: user.to_ascii_lowercase(),
            credential: c.to_string(),
        }),
        _ => Err(Refused::Malformed(CREDENTIAL)),
    }
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.char_indices().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The socket's permissions: owner and group. LoginProxy gets in through
/// the group (or the directory); nobody else does.
pub const SOCKET_MODE: u32 = 0o660;

/// Bind the gateway socket at `path`. The socket is made in a private
/// directory beside it, given [`SOCKET_MODE`], then renamed into place, so
/// it is never reachable with wider permissions (the process umask cannot
/// be changed safely: other threads are already creating files). A stale
/// socket from an earlier run is replaced; a socket still in use, or any
/// other file, is an error.
#[cfg(unix)]
pub fn listen(path: &Path) -> io::Result<std::os::unix::net::UnixListener> {
    use std::os::unix::fs::{DirBuilderExt, FileTypeExt, PermissionsExt};
    use std::os::unix::net::{UnixListener, UnixStream};

    let err = |msg: String| io::Error::new(io::ErrorKind::AlreadyExists, msg);
    if let Ok(m) = std::fs::symlink_metadata(path) {
        if !m.file_type().is_socket() {
            return Err(err(format!(
                "{} exists and is not a socket",
                path.display()
            )));
        }
        if UnixStream::connect(path).is_ok() {
            return Err(err(format!(
                "{} is in use by another server",
                path.display()
            )));
        }
    }
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "no socket file name"))?;
    let dir = path.parent().unwrap_or(Path::new("."));
    let private: PathBuf = dir.join(format!(
        ".{}.{}.tmp",
        name.to_string_lossy(),
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&private);
    std::fs::DirBuilder::new().mode(0o700).create(&private)?;
    let staged = private.join("s");
    let result = (|| {
        let ln = UnixListener::bind(&staged)?;
        std::fs::set_permissions(&staged, std::fs::Permissions::from_mode(SOCKET_MODE))?;
        std::fs::rename(&staged, path)?;
        Ok(ln)
    })();
    let _ = std::fs::remove_dir_all(&private);
    result
}

/// Removes the socket file when the server stops.
pub struct SocketFile(pub PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::{HeaderMap, HeaderValue};

    const U: &str = "0192f1d4-8a3b-7c2e-9f10-1234567890ab";

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.append(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    #[test]
    fn identity_headers() {
        let ok = identity(&headers(&[(USER, U), (CREDENTIAL, "session")])).unwrap();
        assert_eq!(ok.user, U);
        assert_eq!(ok.credential, "session");
        let upper = identity(&headers(&[
            (USER, &U.to_ascii_uppercase()),
            (CREDENTIAL, "access_token"),
        ]))
        .unwrap();
        assert_eq!(upper.user, U, "one spelling of a UUID");

        assert_eq!(identity(&headers(&[])), Err(Refused::Anonymous));
        for bad in [
            vec![(USER, U)],
            vec![(CREDENTIAL, "session")],
            vec![(USER, "alice"), (CREDENTIAL, "session")],
            vec![(USER, &U[..35]), (CREDENTIAL, "session")],
            vec![(USER, U), (CREDENTIAL, "password")],
            vec![(USER, U), (USER, U), (CREDENTIAL, "session")],
            vec![(USER, U), (CREDENTIAL, "session"), (CREDENTIAL, "session")],
        ] {
            assert!(
                matches!(identity(&headers(&bad)), Err(Refused::Malformed(_))),
                "{bad:?}"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn socket_is_private_and_not_stolen() {
        use std::os::unix::fs::PermissionsExt;
        let d = std::env::temp_dir().join(format!("vaultdb-gw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("gw.sock");

        let ln = listen(&p).unwrap();
        let mode = std::fs::metadata(&p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, SOCKET_MODE);
        assert_eq!(
            std::fs::read_dir(&d).unwrap().count(),
            1,
            "no private directory left"
        );
        // In use: refused.
        assert!(listen(&p).is_err());
        // Stale (nobody listening): replaced.
        drop(ln);
        let _ln = listen(&p).unwrap();
        // Not a socket: refused, and left alone.
        let f = d.join("file");
        std::fs::write(&f, "x").unwrap();
        assert!(listen(&f).is_err());
        assert_eq!(std::fs::read_to_string(&f).unwrap(), "x");
        std::fs::remove_dir_all(&d).unwrap();
    }
}
