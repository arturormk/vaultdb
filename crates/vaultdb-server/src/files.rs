//! `GET /files/<path>`: a vault file's bytes, or an image scaled to a bounded
//! size (D22). The route is read-only and needs the same token as the rest.
//!
//! - `?size=N` scales an image so its longer side is at most N pixels (rounded
//!   up to one of [`vaultdb_engine::IMAGE_SIZES`]); other files, and images
//!   already that small, come back as they are (`X-VaultDB-Scaled: false`).
//! - `?rev=<revision>` serves only that revision (409 otherwise), and such a
//!   response never changes, so it may be cached for good.
//! - The ETag is the revision of the bytes actually read (plus the size for
//!   a scaled image); `If-None-Match` gives 304.
//! - Every response forbids MIME sniffing and runs active content (HTML,
//!   SVG) in a sandbox, so a file in the vault cannot use the server's origin.

use axum::body::Body;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;

use crate::ops::{self, Failure, Kind};
use crate::{Api, failure, off_thread};

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    size: Option<String>,
    rev: Option<String>,
}

const SANDBOX: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; sandbox";

fn bad(message: String) -> Failure {
    Failure {
        kind: Kind::BadRequest,
        message,
    }
}

/// Does an `If-None-Match` header name this ETag?
fn matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .map(|t| t.trim().trim_start_matches("W/"))
        .any(|t| t == "*" || t == etag)
}

pub(crate) async fn get_file(
    State(api): State<Api>,
    UrlPath(path): UrlPath<String>,
    Query(q): Query<FileQuery>,
    headers: HeaderMap,
) -> Response {
    let size = match q.size.as_deref().map(str::parse::<u32>) {
        None => None,
        Some(Ok(s)) if s > 0 => Some(s),
        Some(_) => {
            return failure(bad(format!(
                "size must be a number of pixels (1 or more), got {:?}",
                q.size.unwrap_or_default()
            )));
        }
    };
    api.log.line(&format!(
        "[files] {path:?}{}",
        size.map(|s| format!(" size={s}")).unwrap_or_default()
    ));
    let p = path.clone();
    let file = match api
        .core
        .call(move |v| v.file_ref(&p).map_err(Failure::from))
        .await
    {
        Ok(f) => f,
        Err(f) => return failure(f),
    };
    let rev = q.rev.clone();
    let served = off_thread(move || -> ops::Res<_> {
        Ok(match size {
            Some(s) => {
                let img = file.scaled(s, rev.as_deref())?;
                let etag = match img.size {
                    Some(n) => format!("\"{}@{n}\"", img.revision),
                    None => format!("\"{}\"", img.revision),
                };
                (
                    img.bytes,
                    img.mime,
                    img.revision,
                    etag,
                    Some(img.size.is_some()),
                )
            }
            None => {
                let f = file.read(rev.as_deref())?;
                let etag = format!("\"{}\"", f.revision);
                (f.bytes, f.mime, f.revision, etag, None)
            }
        })
    })
    .await;
    let (bytes, mime, revision, etag, scaled) = match served {
        Ok(x) => x,
        Err(f) => return failure(f),
    };
    let cache = if q.rev.is_some() {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    let mut h = HeaderMap::new();
    let mut set = |name: header::HeaderName, value: &str| {
        if let Ok(v) = HeaderValue::from_str(value) {
            h.insert(name, v);
        }
    };
    set(header::ETAG, &etag);
    set(header::CACHE_CONTROL, cache);
    set(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(header::CONTENT_SECURITY_POLICY, SANDBOX);
    set(
        header::HeaderName::from_static("x-vaultdb-revision"),
        &revision,
    );
    if let Some(s) = scaled {
        set(
            header::HeaderName::from_static("x-vaultdb-scaled"),
            if s { "true" } else { "false" },
        );
    }
    if matches(&headers, &etag) {
        return (StatusCode::NOT_MODIFIED, h).into_response();
    }
    set(header::CONTENT_TYPE, &mime);
    let essence = mime.split(';').next().unwrap_or("").trim();
    if matches!(essence, "text/html" | "application/xhtml+xml") {
        set(header::CONTENT_DISPOSITION, "attachment");
    }
    (StatusCode::OK, h, Body::from(bytes)).into_response()
}
