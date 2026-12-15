//! Signed links to files (D25): `GET /files/<path>?exp=…&sig=…` without the
//! token, so a browser's `<img>`, `<video>`, `<audio>` and plain links can
//! load vault files, which cannot send an `Authorization` header.
//!
//! A link is made by an authenticated call (`sign_url`) and is good for one
//! path, with the `size` and `rev` it was made with, until `exp` (Unix
//! seconds). It only reads: uploads, tus and `/api` always need the token.
//! The signature is a keyed blake3 of a JSON array of exactly what the link
//! allows, so no other query can produce the same signed message. The key is
//! `.vaultdb/link.key`, not the token; rotating it (`--rotate-token`)
//! revokes every link.

use std::time::{SystemTime, UNIX_EPOCH};

use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};

/// Default and longest lifetime of a link, in seconds.
pub const DEFAULT_TTL: u64 = 3600;
pub const MAX_TTL: u64 = 24 * 3600;

/// Characters kept as they are in a path segment (RFC 3986 unreserved).
const SEGMENT: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

/// Signs and checks links, with the key and the server's address.
#[derive(Clone)]
pub struct Links {
    key: [u8; 32],
    /// `http://127.0.0.1:<port>`, to make whole URLs.
    base: String,
}

/// What a link allows: one path, maybe one size and one revision, until a time.
#[derive(Debug, PartialEq)]
pub struct Grant {
    pub path: String,
    pub size: Option<u32>,
    pub rev: Option<String>,
    pub exp: u64,
}

/// Why a link is refused.
#[derive(Debug, PartialEq)]
pub enum Refused {
    /// Not a well-formed link (unknown or repeated parameters, bad values).
    Malformed(&'static str),
    BadSignature,
    Expired,
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Links {
    pub fn new(key: [u8; 32], base: String) -> Links {
        Links { key, base }
    }

    fn mac(&self, g: &Grant) -> String {
        let msg = serde_json::json!(["vaultdb-link-1", g.path, g.size, g.rev, g.exp]).to_string();
        blake3::keyed_hash(&self.key, msg.as_bytes()).to_hex()[..32].to_string()
    }

    /// The link for `g`, relative (`/files/...`) and whole.
    pub fn sign(&self, g: &Grant) -> (String, String) {
        let path: Vec<String> = g
            .path
            .split('/')
            .map(|s| utf8_percent_encode(s, SEGMENT).to_string())
            .collect();
        let mut q = form_urlencoded::Serializer::new(String::new());
        if let Some(s) = g.size {
            q.append_pair("size", &s.to_string());
        }
        if let Some(r) = &g.rev {
            q.append_pair("rev", r);
        }
        q.append_pair("exp", &g.exp.to_string());
        q.append_pair("sig", &self.mac(g));
        let rel = format!("/files/{}?{}", path.join("/"), q.finish());
        let whole = format!("{}{rel}", self.base);
        (rel, whole)
    }

    /// Check a request for `/files/<raw_path>` with `query`: `Ok` when it is
    /// a link this server made, unchanged and not expired.
    pub fn verify(&self, raw_path: &str, query: &str, now: u64) -> Result<Grant, Refused> {
        let path = percent_decode_str(raw_path)
            .decode_utf8()
            .map_err(|_| Refused::Malformed("the path is not UTF-8"))?
            .into_owned();
        let (mut size, mut rev, mut exp, mut sig) = (None, None, None, None);
        for (k, v) in form_urlencoded::parse(query.as_bytes()) {
            let slot = match k.as_ref() {
                "size" => &mut size,
                "rev" => &mut rev,
                "exp" => &mut exp,
                "sig" => &mut sig,
                _ => return Err(Refused::Malformed("a parameter a link does not have")),
            };
            if slot.replace(v.into_owned()).is_some() {
                return Err(Refused::Malformed("a parameter given twice"));
            }
        }
        let number = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
        let size = match size {
            Some(s) if number(&s) => Some(s.parse().map_err(|_| Refused::Malformed("size"))?),
            Some(_) => return Err(Refused::Malformed("size")),
            None => None,
        };
        let exp = match exp {
            Some(e) if number(&e) => e.parse().map_err(|_| Refused::Malformed("exp"))?,
            _ => return Err(Refused::Malformed("exp")),
        };
        let sig = sig.ok_or(Refused::Malformed("sig"))?;
        let g = Grant {
            path,
            size,
            rev,
            exp,
        };
        let want = self.mac(&g);
        // Constant time: the signature is the secret part.
        let same = sig.len() == want.len()
            && sig
                .bytes()
                .zip(want.bytes())
                .fold(0u8, |acc, (a, b)| acc | (a ^ b))
                == 0;
        if !same {
            return Err(Refused::BadSignature);
        }
        if now > g.exp {
            return Err(Refused::Expired);
        }
        Ok(g)
    }
}

/// Unix seconds as `2026-12-15T21:07:05Z`.
pub fn iso_utc(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!(
        "{y:04}-{m:02}-{d:02}T{:02}:{:02}:{:02}Z",
        rem / 3600,
        rem / 60 % 60,
        rem % 60
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn links() -> Links {
        Links::new([7; 32], "http://127.0.0.1:1".into())
    }

    fn grant() -> Grant {
        Grant {
            path: "Attachments/my photo é.jpg".into(),
            size: Some(512),
            rev: Some("blake3:ab".into()),
            exp: 2_000_000_000,
        }
    }

    fn split(rel: &str) -> (&str, &str) {
        let rest = rel.strip_prefix("/files/").unwrap();
        rest.split_once('?').unwrap()
    }

    #[test]
    fn a_link_verifies_as_made() {
        let l = links();
        let (rel, whole) = l.sign(&grant());
        assert!(whole.starts_with("http://127.0.0.1:1/files/Attachments/my%20photo%20%C3%A9.jpg?"));
        let (p, q) = split(&rel);
        assert_eq!(l.verify(p, q, 1_000).unwrap(), grant());
    }

    #[test]
    fn any_change_is_refused() {
        let l = links();
        let (rel, _) = l.sign(&grant());
        let (p, q) = split(&rel);
        // Another path, another size, no size, no revision, a later expiry.
        assert_eq!(
            l.verify("Attachments/other.jpg", q, 0),
            Err(Refused::BadSignature)
        );
        for (from, to) in [
            ("size=512", "size=1024"),
            ("size=512&", ""),
            ("rev=blake3%3Aab&", ""),
            ("exp=2000000000", "exp=2000000001"),
        ] {
            let q2 = q.replacen(from, to, 1);
            assert_ne!(q2, q, "{from}");
            assert!(l.verify(p, &q2, 0).is_err(), "{from} -> {to}");
        }
        // Extra or repeated parameters, and a signature from another key.
        assert!(matches!(
            l.verify(p, &format!("{q}&x=1"), 0),
            Err(Refused::Malformed(_))
        ));
        assert!(matches!(
            l.verify(p, &format!("size=512&{q}"), 0),
            Err(Refused::Malformed(_))
        ));
        let other = Links::new([8; 32], String::new());
        assert_eq!(other.verify(p, q, 0), Err(Refused::BadSignature));
    }

    #[test]
    fn links_expire() {
        let l = links();
        let mut g = grant();
        g.exp = 100;
        let (rel, _) = l.sign(&g);
        let (p, q) = split(&rel);
        assert!(l.verify(p, q, 100).is_ok());
        assert_eq!(l.verify(p, q, 101), Err(Refused::Expired));
    }

    #[test]
    fn iso_dates() {
        assert_eq!(iso_utc(0), "1970-01-01T00:00:00Z");
        assert_eq!(iso_utc(951_782_400), "2000-02-29T00:00:00Z");
        assert_eq!(iso_utc(1_797_368_825), "2026-12-15T21:07:05Z");
    }
}
