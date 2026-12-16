//! `GET /files/<path>`: a vault file's bytes, or an image scaled to a bounded
//! size (D22). The route is read-only and needs the same token as the rest.
//!
//! - `?size=N` scales an image so its longer side is at most N pixels (rounded
//!   up to one of [`vaultdb_engine::IMAGE_SIZES`]); images it cannot decode
//!   (SVG, HEIC, …), and images already that small, come back as they are
//!   (`X-VaultDB-Scaled: false`). A file that is not an image gives 415.
//! - `?rev=<revision>` serves only that revision (409 otherwise), and such a
//!   response never changes, so it may be cached for good.
//! - The ETag is the revision of the bytes actually read (plus the size for
//!   a scaled image); `If-None-Match` gives 304.
//! - `Range: bytes=a-b` (one range) gives 206 with just those bytes, for
//!   video players and downloads in pieces; `If-Range` with the ETag makes
//!   sure the pieces are of one version. Files are streamed, never held in
//!   memory; a file written in place while it is sent fails the transfer
//!   rather than mixing two versions.
//! - Every response forbids MIME sniffing and runs active content (HTML,
//!   SVG) in a sandbox, so a file in the vault cannot use the server's origin.
//!
//! `PUT /files/<path>` writes a file (not a note) from the raw request body,
//! streamed to `.vaultdb/uploads/` and hashed as it arrives, then committed
//! like `attach_file`/`replace_file`. It must say what it expects:
//! `If-None-Match: *` creates a file that must not exist, `If-Match:
//! "<revision>"` replaces the file at that revision (the old version goes to
//! `.trash/`). Neither gives 428: nothing is ever overwritten blindly (C12).
//! A precondition that fails gives 412.

use std::io::SeekFrom;

use axum::body::{Body, Bytes};
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use futures_util::StreamExt;
use serde::Deserialize;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use vaultdb_engine::{ConflictCopy, Error, MAX_UPLOAD, OpenFile, Staged};

use crate::ops::{self, Failure, Kind};
use crate::{Api, failure, failure_with, off_thread};

#[derive(Debug, Deserialize)]
pub struct FileQuery {
    size: Option<String>,
    rev: Option<String>,
}

const SANDBOX: &str = "default-src 'none'; img-src data:; style-src 'unsafe-inline'; sandbox";

pub(crate) fn bad(message: String) -> Failure {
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
    let cache = if q.rev.is_some() {
        "private, max-age=31536000, immutable"
    } else {
        "private, no-cache"
    };
    let rev = q.rev.clone();
    let Some(size) = size else {
        return match off_thread(move || file.open(rev.as_deref()).map_err(Failure::from)).await {
            Ok(f) => send_file(f, &headers, cache).await,
            Err(f) => failure(f),
        };
    };
    let served = off_thread(move || -> ops::Res<_> {
        let img = match file.scaled(size, rev.as_deref()) {
            // 415, not the whole file: a thumbnail of a video or PDF would
            // otherwise be the video or PDF itself.
            Err(e @ Error::NotAnImage { .. }) => return Ok(Err(Failure::from(e))),
            r => r?,
        };
        let etag = match img.size {
            Some(n) => format!("\"{}@{n}\"", img.revision),
            None => format!("\"{}\"", img.revision),
        };
        Ok(Ok((
            img.bytes,
            img.mime,
            img.revision,
            etag,
            img.size.is_some(),
        )))
    })
    .await;
    let (bytes, mime, revision, etag, scaled) = match served {
        Ok(Ok(x)) => x,
        Ok(Err(f)) => {
            let mut r = failure(f);
            *r.status_mut() = StatusCode::UNSUPPORTED_MEDIA_TYPE;
            return r;
        }
        Err(f) => return failure(f),
    };
    let mut h = common_headers(&etag, &revision, cache);
    set(
        &mut h,
        header::HeaderName::from_static("x-vaultdb-scaled"),
        if scaled { "true" } else { "false" },
    );
    if matches(&headers, &etag) {
        return (StatusCode::NOT_MODIFIED, h).into_response();
    }
    set_type(&mut h, &mime);
    (StatusCode::OK, h, Body::from(bytes)).into_response()
}

pub(crate) fn set(h: &mut HeaderMap, name: header::HeaderName, value: &str) {
    if let Ok(v) = HeaderValue::from_str(value) {
        h.insert(name, v);
    }
}

fn common_headers(etag: &str, revision: &str, cache: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    set(&mut h, header::ETAG, etag);
    set(&mut h, header::CACHE_CONTROL, cache);
    set(&mut h, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(&mut h, header::CONTENT_SECURITY_POLICY, SANDBOX);
    // A signed link in the URL must not leak through the Referer of
    // whatever a served file links to.
    set(&mut h, header::REFERRER_POLICY, "no-referrer");
    set(
        &mut h,
        header::HeaderName::from_static("x-vaultdb-revision"),
        revision,
    );
    h
}

fn set_type(h: &mut HeaderMap, mime: &str) {
    set(h, header::CONTENT_TYPE, mime);
    let essence = mime.split(';').next().unwrap_or("").trim();
    if matches!(essence, "text/html" | "application/xhtml+xml") {
        set(h, header::CONTENT_DISPOSITION, "attachment");
    }
}

/// The byte range to send, from `Range` and `If-Range`: `Ok(None)` for the
/// whole file, `Err(())` when no requested range is inside it (416).
/// Malformed ranges, several ranges, and an `If-Range` naming another
/// version all mean the whole file, as RFC 9110 allows.
fn wanted_range(
    headers: &HeaderMap,
    etag: &str,
    size: u64,
) -> Result<Option<std::ops::RangeInclusive<u64>>, ()> {
    let Some(range) = headers.get(header::RANGE).and_then(|v| v.to_str().ok()) else {
        return Ok(None);
    };
    if let Some(if_range) = headers.get(header::IF_RANGE) {
        // Only a strong ETag can vouch for the bytes (a date cannot).
        if if_range.to_str().ok().map(str::trim) != Some(etag) {
            return Ok(None);
        }
    }
    let Ok(parsed) = http_range_header::parse_range_header(range) else {
        return Ok(None);
    };
    match parsed.validate(size) {
        Ok(mut ranges) if ranges.len() == 1 => Ok(ranges.pop()),
        Ok(_) => Ok(None),
        Err(http_range_header::RangeUnsatisfiableError::Unsatisfiable) => Err(()),
        Err(_) => Ok(None),
    }
}

/// Stream an open file (or one range of it).
async fn send_file(f: OpenFile, headers: &HeaderMap, cache: &str) -> Response {
    let etag = format!("\"{}\"", f.revision);
    let mut h = common_headers(&etag, &f.revision, cache);
    set(&mut h, header::ACCEPT_RANGES, "bytes");
    if matches(headers, &etag) {
        return (StatusCode::NOT_MODIFIED, h).into_response();
    }
    let (status, start, len) = match wanted_range(headers, &etag, f.size) {
        Ok(None) => (StatusCode::OK, 0, f.size),
        Ok(Some(r)) => {
            set(
                &mut h,
                header::CONTENT_RANGE,
                &format!("bytes {}-{}/{}", r.start(), r.end(), f.size),
            );
            (
                StatusCode::PARTIAL_CONTENT,
                *r.start(),
                r.end() - r.start() + 1,
            )
        }
        Err(()) => {
            set(
                &mut h,
                header::CONTENT_RANGE,
                &format!("bytes */{}", f.size),
            );
            return (StatusCode::RANGE_NOT_SATISFIABLE, h).into_response();
        }
    };
    set_type(&mut h, &f.mime);
    set(&mut h, header::CONTENT_LENGTH, &len.to_string());
    // A second descriptor of the same open file reads; `f` stays to check,
    // at the end, that nobody wrote into the file meanwhile.
    let reader = match f.file.try_clone() {
        Ok(r) => r,
        Err(e) => return failure(internal(format!("{:?}: {e}", f.path))),
    };
    let mut reader = tokio::fs::File::from_std(reader);
    if let Err(e) = reader.seek(SeekFrom::Start(start)).await {
        return failure(internal(format!("{:?}: {e}", f.path)));
    }
    if len == 0 {
        return (status, h, Body::empty()).into_response();
    }
    // All but the last byte, then the last byte only if nobody wrote into
    // the file meanwhile. Once a client has Content-Length bytes it takes the
    // response as complete, so a later error would go unseen: holding back
    // the last byte makes a mixed version arrive short, which every client
    // reports as a failed transfer.
    let body = tokio_util::io::ReaderStream::with_capacity(reader.take(len - 1), 256 << 10);
    let last = start + len - 1;
    let tail = futures_util::stream::once(async move {
        let path = f.path.clone();
        // May read the file again (one changed just now): off the runtime.
        let byte = tokio::task::spawn_blocking(move || {
            use std::os::unix::fs::FileExt;
            let mut b = [0u8; 1];
            match f.file.read_exact_at(&mut b, last) {
                Ok(()) if f.unchanged() => Some(b),
                _ => None,
            }
        })
        .await
        .ok()
        .flatten();
        byte.map(|b| Bytes::copy_from_slice(&b)).ok_or_else(|| {
            std::io::Error::other(format!("{path:?} was written to while it was sent"))
        })
    });
    (status, h, Body::from_stream(body.chain(tail))).into_response()
}

pub(crate) fn internal(message: String) -> Failure {
    Failure {
        kind: Kind::Internal,
        message,
    }
}

/// What a `PUT` may change, from its conditional headers.
enum Precondition {
    Create,
    Replace(String),
}

fn precondition(headers: &HeaderMap) -> Result<Precondition, Response> {
    let one = |name: header::HeaderName| -> Result<Option<String>, Response> {
        let mut values = headers.get_all(name.clone()).iter();
        match (values.next(), values.next()) {
            (None, _) => Ok(None),
            (Some(v), None) => match v.to_str() {
                Ok(v) => Ok(Some(v.trim().to_string())),
                Err(_) => Err(failure(bad(format!("{name} is not readable text")))),
            },
            _ => Err(failure(bad(format!("give {name} once")))),
        }
    };
    match (one(header::IF_NONE_MATCH)?, one(header::IF_MATCH)?) {
        (Some(v), None) if v == "*" => Ok(Precondition::Create),
        (None, Some(v)) => match v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
            Some(rev) if !rev.is_empty() && !rev.contains('"') => {
                Ok(Precondition::Replace(rev.to_string()))
            }
            _ => Err(failure(bad(format!(
                "If-Match must be the file's ETag, one quoted revision like \"blake3:…\" \
                 (got {v}); a weak tag, a list or * cannot say which version you replace"
            )))),
        },
        (None, None) => Err((
            StatusCode::PRECONDITION_REQUIRED,
            axum::Json(serde_json::json!({ "error": bad(
                "say what you expect at this path: If-None-Match: * to create a new file, \
                 or If-Match: \"<revision>\" (the ETag from GET) to replace that version"
                    .into()
            ) })),
        )
            .into_response()),
        _ => Err(failure(bad(
            "give either If-None-Match: * (create) or If-Match (replace), not both".into(),
        ))),
    }
}

/// Removes a staged upload when dropped, wherever the request ends.
struct Cleanup(std::path::PathBuf);

impl Drop for Cleanup {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

pub(crate) async fn put_file(
    State(api): State<Api>,
    UrlPath(path): UrlPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let pre = match precondition(&headers) {
        Ok(p) => p,
        Err(r) => return r,
    };
    let declared = headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if declared.is_some_and(|n| n > MAX_UPLOAD) {
        return too_big();
    }
    api.log.line(&format!(
        "[files] PUT {path:?} ({})",
        match &pre {
            Precondition::Create => "create".to_string(),
            Precondition::Replace(r) => format!("replace {r}"),
        }
    ));
    let p = path.clone();
    let dir = match api
        .core
        .call(move |v| {
            v.check_upload_path(&p)?;
            v.uploads_dir()
        })
        .await
    {
        Ok(d) => d,
        Err(e) => return failure(e.into()),
    };
    let mut name = [0u8; 16];
    if let Err(e) = getrandom::fill(&mut name) {
        return failure(internal(e.to_string()));
    }
    let hex: String = name.iter().map(|b| format!("{b:02x}")).collect();
    let file = dir.join(format!("{hex}.part"));
    let _cleanup = Cleanup(file.clone());
    let staged = match receive(&file, body).await {
        Ok(s) => s,
        Err(Received::TooBig) => return too_big(),
        Err(Received::Failed(f)) => return failure(f),
    };
    let expected = match pre {
        Precondition::Create => None,
        Precondition::Replace(rev) => Some(rev),
    };
    match commit_staged(&api, path, staged, expected).await {
        Ok((status, h, out)) => (status, h, axum::Json(out)).into_response(),
        Err(r) => r,
    }
}

/// Commit an upload staged on disk: create `rel` (`expected` is `None`) or
/// replace it at revision `expected`. The status (201 or 200), headers with
/// the new revision, and the same JSON as `attach_file`/`replace_file`; a
/// failed precondition is 412.
pub(crate) async fn commit_staged(
    api: &Api,
    rel: String,
    staged: Staged,
    expected: Option<String>,
) -> Result<(StatusCode, HeaderMap, serde_json::Value), Response> {
    let (done, copies) = api
        .core
        .call(move |v| {
            v.take_conflict_copies();
            let done = match expected {
                None => v.attach_staged(&rel, &staged).map(|a| {
                    (
                        StatusCode::CREATED,
                        serde_json::to_value(ops::AttachOut::from(a)),
                    )
                }),
                Some(rev) => v.replace_staged(&rel, &staged, &rev).map(|r| {
                    (
                        StatusCode::OK,
                        serde_json::to_value(ops::ReplaceFileOut::from(r)),
                    )
                }),
            };
            (done, v.take_conflict_copies())
        })
        .await;
    match done {
        Ok((status, Ok(out))) => {
            let revision = out["revision"].as_str().unwrap_or_default().to_string();
            Ok((status, revision_headers(&revision), out))
        }
        Ok((_, Err(e))) => Err(failure(internal(e.to_string()))),
        Err(e) => Err(precondition_failure(e, copies)),
    }
}

pub(crate) fn revision_headers(revision: &str) -> HeaderMap {
    let mut h = HeaderMap::new();
    set(&mut h, header::ETAG, &format!("\"{revision}\""));
    set(
        &mut h,
        header::HeaderName::from_static("x-vaultdb-revision"),
        revision,
    );
    h
}

/// An engine error as a response, where "it exists" and "it is at another
/// revision" are failed HTTP preconditions (412).
pub(crate) fn precondition_failure(e: Error, copies: Vec<ConflictCopy>) -> Response {
    match e {
        Error::Conflict { .. } | Error::AlreadyExists(_) => {
            let mut f = Failure::from(e);
            f.kind = Kind::Conflict;
            (
                StatusCode::PRECONDITION_FAILED,
                axum::Json(ops::error_json(&f, copies)),
            )
                .into_response()
        }
        e => failure_with(e.into(), copies),
    }
}

pub(crate) fn too_big() -> Response {
    let f = bad(format!(
        "the file is over the limit of {} GB",
        MAX_UPLOAD >> 30
    ));
    (
        StatusCode::PAYLOAD_TOO_LARGE,
        axum::Json(serde_json::json!({ "error": f })),
    )
        .into_response()
}

pub(crate) enum Received {
    TooBig,
    Failed(Failure),
}

/// Append the request body to `out`, at most `limit` bytes, feeding
/// `hash` if given. Whatever arrived is flushed to the file even when the
/// body breaks off (a resumable upload keeps it). Returns the bytes written.
pub(crate) async fn append_body(
    out: &mut tokio::fs::File,
    body: Body,
    limit: u64,
    mut hash: Option<&mut blake3::Hasher>,
) -> Result<u64, Received> {
    let io = |e: std::io::Error| Received::Failed(internal(format!("staging the upload: {e}")));
    let mut size: u64 = 0;
    let mut chunks = body.into_data_stream();
    let mut outcome = Ok(());
    while let Some(chunk) = chunks.next().await {
        let chunk: Bytes = match chunk {
            Ok(c) => c,
            Err(e) => {
                outcome = Err(Received::Failed(bad(format!(
                    "the upload did not arrive whole: {e}"
                ))));
                break;
            }
        };
        if size + chunk.len() as u64 > limit {
            outcome = Err(Received::TooBig);
            break;
        }
        if let Some(h) = hash.as_deref_mut() {
            h.update(&chunk);
        }
        if let Err(e) = out.write_all(&chunk).await {
            outcome = Err(io(e));
            break;
        }
        size += chunk.len() as u64;
    }
    out.flush().await.map_err(io)?;
    outcome.map(|()| size)
}

/// Write the request body to `file`, hashing it as it arrives, then seal it
/// (fsync, and hash what is on disk) off the engine's thread, so that the
/// commit holds the vault write lock only to rename it.
async fn receive(file: &std::path::Path, body: Body) -> Result<Staged, Received> {
    let io = |e: std::io::Error| Received::Failed(internal(format!("staging the upload: {e}")));
    let mut out = tokio::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(file)
        .await
        .map_err(io)?;
    let mut hash = blake3::Hasher::new();
    let size = append_body(&mut out, body, MAX_UPLOAD, Some(&mut hash)).await?;
    drop(out);
    let arrived = format!("blake3:{}", hash.finalize().to_hex());
    let path = file.to_path_buf();
    let staged = crate::off_thread(move || {
        Staged::seal(&path).map_err(|e| internal(format!("staging the upload: {e}")))
    })
    .await
    .map_err(Received::Failed)?;
    if staged.revision() != arrived || staged.size() != size {
        return Err(Received::Failed(internal(format!(
            "the upload arrived as {arrived} ({size} bytes) but was stored as {} ({} bytes): \
             nothing was written; upload it again",
            staged.revision(),
            staged.size()
        ))));
    }
    Ok(staged)
}
