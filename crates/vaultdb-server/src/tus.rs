//! Resumable uploads with the tus protocol 1.0 (<https://tus.io>): core,
//! creation, creation-with-upload, termination and expiration (D24).
//!
//! An upload is created with `POST /uploads`, which names the vault path in
//! `Upload-Metadata`, then sent in any number of `PATCH /uploads/<id>`
//! requests, each appending at the offset `HEAD /uploads/<id>` reports. A
//! connection that breaks loses only what had not arrived. When the last
//! byte arrives, the upload is committed exactly as `PUT /files/<path>`
//! commits: nothing is in the vault before that.
//!
//! Metadata keys (values base64, as tus specifies):
//! - `path` (required): the vault path of the file to write.
//! - `expected_revision`: replace the file at this revision (the old version
//!   goes to `.trash/`). Without it the upload creates a file that must not
//!   exist: never a blind overwrite (C12).
//! - `content_revision`: the client's `blake3:` revision of the whole file,
//!   checked before committing (end-to-end integrity).
//!
//! The precondition is checked when the upload is created, so a client
//! learns at once that it cannot land, and again at the commit, which is
//! what counts. Uploads live in `.vaultdb/uploads/` as `<id>.part` (the
//! bytes) and `<id>.json` (what to do with them); nobody adding to one for
//! a day deletes it. After the commit, `GET /uploads/<id>` gives the result
//! (the JSON of `attach_file` or `replace_file`) for as long again.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::SystemTime;

use axum::body::Body;
use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use vaultdb_engine::{MAX_UPLOAD, Staged};

use crate::files::{
    Received, append_body, bad, commit_staged, internal, precondition_failure, set, too_big,
};
use crate::ops::Failure;
use crate::{Api, failure, off_thread};

const VERSION: &str = "1.0.0";
const EXTENSIONS: &str = "creation,creation-with-upload,termination,expiration";
const OFFSET_STREAM: &str = "application/offset+octet-stream";

/// What is kept about an upload, beside its bytes.
#[derive(Debug, Serialize, Deserialize)]
struct Info {
    path: String,
    length: u64,
    expected_revision: Option<String>,
    content_revision: Option<String>,
    /// Set once committed: the result of the commit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    result: Option<serde_json::Value>,
}

/// Uploads a request is changing: one at a time each.
static BUSY: Mutex<Option<HashSet<String>>> = Mutex::new(None);

struct Busy(String);

impl Busy {
    fn take(id: &str) -> Option<Busy> {
        let mut set = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        set.get_or_insert_with(HashSet::new)
            .insert(id.to_string())
            .then(|| Busy(id.to_string()))
    }
}

impl Drop for Busy {
    fn drop(&mut self) {
        let mut set = BUSY.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = set.as_mut() {
            s.remove(&self.0);
        }
    }
}

fn status(code: StatusCode, message: &str) -> Response {
    let mut r = (
        code,
        axum::Json(serde_json::json!({ "error": bad(message.to_string()) })),
    )
        .into_response();
    set(r.headers_mut(), tus_resumable(), VERSION);
    r
}

fn tus_resumable() -> header::HeaderName {
    header::HeaderName::from_static("tus-resumable")
}

fn name(n: &'static str) -> header::HeaderName {
    header::HeaderName::from_static(n)
}

fn text<'a>(headers: &'a HeaderMap, n: &str) -> Option<&'a str> {
    headers.get(n).and_then(|v| v.to_str().ok()).map(str::trim)
}

/// Every request but `OPTIONS` must speak this version (412 otherwise).
fn check_version(headers: &HeaderMap) -> Result<(), Response> {
    if text(headers, "tus-resumable") == Some(VERSION) {
        return Ok(());
    }
    let mut r = status(
        StatusCode::PRECONDITION_FAILED,
        &format!("send Tus-Resumable: {VERSION} (the tus protocol version this server speaks)"),
    );
    set(r.headers_mut(), name("tus-version"), VERSION);
    Err(r)
}

/// `Upload-Metadata`: comma-separated `key base64value` pairs.
fn metadata(headers: &HeaderMap) -> Result<HashMap<String, String>, String> {
    let mut out = HashMap::new();
    let Some(raw) = text(headers, "upload-metadata") else {
        return Ok(out);
    };
    for pair in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once(' ').unwrap_or((pair, ""));
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(value.trim())
            .map_err(|_| format!("Upload-Metadata: the value of {key:?} is not base64"))?;
        let value = String::from_utf8(bytes)
            .map_err(|_| format!("Upload-Metadata: the value of {key:?} is not UTF-8 text"))?;
        out.insert(key.to_string(), value);
    }
    Ok(out)
}

/// An upload id: 32 lowercase hex digits (never a path).
fn valid_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

struct Files {
    part: PathBuf,
    info: PathBuf,
}

fn files_of(dir: &Path, id: &str) -> Files {
    Files {
        part: dir.join(format!("{id}.part")),
        info: dir.join(format!("{id}.json")),
    }
}

async fn uploads_dir(api: &Api) -> Result<PathBuf, Response> {
    api.core
        .call(|v| v.uploads_dir())
        .await
        .map_err(|e| failure(e.into()))
}

fn read_info(f: &Files) -> Option<Info> {
    serde_json::from_slice(&std::fs::read(&f.info).ok()?).ok()
}

fn write_info(f: &Files, info: &Info) -> Result<(), Response> {
    let tmp = f.info.with_extension("json.tmp");
    let bytes = serde_json::to_vec(info).map_err(|e| failure(internal(e.to_string())))?;
    std::fs::write(&tmp, bytes)
        .and_then(|()| std::fs::rename(&tmp, &f.info))
        .map_err(|e| failure(internal(format!("recording the upload: {e}"))))
}

/// When an upload last received data (or was created).
fn last_activity(f: &Files) -> SystemTime {
    [&f.part, &f.info]
        .iter()
        .filter_map(|p| std::fs::metadata(p).and_then(|m| m.modified()).ok())
        .max()
        .unwrap_or_else(SystemTime::now)
}

fn expires(api_lifetime: std::time::Duration, f: &Files) -> String {
    httpdate::fmt_http_date(last_activity(f) + api_lifetime)
}

fn offset_of(f: &Files, info: &Info) -> u64 {
    if info.result.is_some() {
        info.length
    } else {
        std::fs::metadata(&f.part).map_or(0, |m| m.len())
    }
}

/// `OPTIONS /uploads`: what this server supports.
pub(crate) async fn options() -> Response {
    let mut h = HeaderMap::new();
    set(&mut h, tus_resumable(), VERSION);
    set(&mut h, name("tus-version"), VERSION);
    set(&mut h, name("tus-extension"), EXTENSIONS);
    set(&mut h, name("tus-max-size"), &MAX_UPLOAD.to_string());
    (StatusCode::NO_CONTENT, h).into_response()
}

/// `POST /uploads`: create an upload (and with a body, start it).
pub(crate) async fn create(State(api): State<Api>, headers: HeaderMap, body: Body) -> Response {
    if let Err(r) = check_version(&headers) {
        return r;
    }
    if headers.contains_key("upload-defer-length") {
        return status(
            StatusCode::BAD_REQUEST,
            "Upload-Defer-Length is not supported: give Upload-Length",
        );
    }
    let length = match text(&headers, "upload-length").map(str::parse::<u64>) {
        Some(Ok(n)) if n > 0 => n,
        Some(Ok(_)) => return status(StatusCode::BAD_REQUEST, "the file is empty"),
        _ => {
            return status(
                StatusCode::BAD_REQUEST,
                "give Upload-Length: the size of the whole file, in bytes",
            );
        }
    };
    if length > MAX_UPLOAD {
        return too_big();
    }
    let meta = match metadata(&headers) {
        Ok(m) => m,
        Err(e) => return status(StatusCode::BAD_REQUEST, &e),
    };
    let Some(path) = meta.get("path").cloned() else {
        return status(
            StatusCode::BAD_REQUEST,
            "Upload-Metadata needs path: the vault path to write, like \"Attachments/talk.mp4\"",
        );
    };
    let expected = meta.get("expected_revision").cloned();
    let content_revision = meta.get("content_revision").cloned();
    if content_revision
        .as_deref()
        .is_some_and(|r| !r.starts_with("blake3:"))
    {
        return status(
            StatusCode::BAD_REQUEST,
            "content_revision must be a VaultDB revision, \"blake3:<hex>\"",
        );
    }
    api.log.line(&format!(
        "[uploads] create {path:?} ({length} bytes{})",
        expected
            .as_deref()
            .map(|r| format!(", replacing {r}"))
            .unwrap_or_default()
    ));
    let (p, e) = (path.clone(), expected.clone());
    let checked = api
        .core
        .call(move |v| {
            v.check_upload(&p, e.as_deref())?;
            Ok::<_, vaultdb_engine::Error>((v.uploads_dir()?, v.upload_lifetime()))
        })
        .await;
    let (dir, lifetime) = match checked {
        Ok(x) => x,
        Err(e) => return precondition_failure(e),
    };
    let mut raw = [0u8; 16];
    if let Err(e) = getrandom::fill(&mut raw) {
        return failure(internal(e.to_string()));
    }
    let id: String = raw.iter().map(|b| format!("{b:02x}")).collect();
    let f = files_of(&dir, &id);
    let info = Info {
        path,
        length,
        expected_revision: expected,
        content_revision,
        result: None,
    };
    if let Err(e) = std::fs::File::create_new(&f.part) {
        return failure(internal(format!("creating the upload: {e}")));
    }
    if let Err(r) = write_info(&f, &info) {
        let _ = std::fs::remove_file(&f.part);
        return r;
    }
    let mut h = HeaderMap::new();
    set(&mut h, tus_resumable(), VERSION);
    set(&mut h, header::LOCATION, &format!("/uploads/{id}"));
    // creation-with-upload: the first bytes may come with the request.
    let with_data = text(&headers, "content-type") == Some(OFFSET_STREAM);
    if with_data {
        let _busy = Busy::take(&id);
        match receive(&api, &f, info, 0, body).await {
            Ok(Progress::More(offset)) => {
                set(&mut h, name("upload-offset"), &offset.to_string());
            }
            Ok(Progress::Done(offset, done)) => {
                set(&mut h, name("upload-offset"), &offset.to_string());
                h.extend(done);
            }
            Err(r) => return r,
        }
    }
    set(&mut h, name("upload-expires"), &expires(lifetime, &f));
    (StatusCode::CREATED, h).into_response()
}

/// Find an upload: its files and what is kept about it, or 404.
async fn find(api: &Api, id: &str) -> Result<(Files, Info, std::time::Duration), Response> {
    if !valid_id(id) {
        return Err(status(StatusCode::NOT_FOUND, "no such upload"));
    }
    let dir = uploads_dir(api).await?;
    let lifetime = api.core.call(|v| v.upload_lifetime()).await;
    let f = files_of(&dir, id);
    match read_info(&f) {
        Some(info) => Ok((f, info, lifetime)),
        None => Err(status(
            StatusCode::NOT_FOUND,
            "no such upload (it may have expired, been deleted, or failed to commit)",
        )),
    }
}

/// `HEAD /uploads/<id>`: how much has arrived.
pub(crate) async fn head(
    State(api): State<Api>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_version(&headers) {
        return r;
    }
    let (f, info, lifetime) = match find(&api, &id).await {
        Ok(x) => x,
        Err(r) => return (r.status(), r.headers().clone()).into_response(),
    };
    let mut h = HeaderMap::new();
    set(&mut h, tus_resumable(), VERSION);
    set(
        &mut h,
        name("upload-offset"),
        &offset_of(&f, &info).to_string(),
    );
    set(&mut h, name("upload-length"), &info.length.to_string());
    set(&mut h, header::CACHE_CONTROL, "no-store");
    set(&mut h, name("upload-expires"), &expires(lifetime, &f));
    (StatusCode::OK, h).into_response()
}

/// `GET /uploads/<id>`: what is kept about an upload, with the result of
/// its commit once done.
pub(crate) async fn get(State(api): State<Api>, UrlPath(id): UrlPath<String>) -> Response {
    let (f, info, _) = match find(&api, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let offset = offset_of(&f, &info);
    axum::Json(serde_json::json!({
        "path": info.path,
        "length": info.length,
        "offset": offset,
        "expected_revision": info.expected_revision,
        "content_revision": info.content_revision,
        "done": info.result.is_some(),
        "result": info.result,
    }))
    .into_response()
}

/// `PATCH /uploads/<id>`: append bytes at `Upload-Offset`.
pub(crate) async fn patch(
    State(api): State<Api>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    if let Err(r) = check_version(&headers) {
        return r;
    }
    if text(&headers, "content-type") != Some(OFFSET_STREAM) {
        return status(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            &format!("send the bytes as Content-Type: {OFFSET_STREAM}"),
        );
    }
    let Some(offset) = text(&headers, "upload-offset").and_then(|v| v.parse::<u64>().ok()) else {
        return status(
            StatusCode::BAD_REQUEST,
            "give Upload-Offset: where these bytes go (HEAD tells how much has arrived)",
        );
    };
    let (f, info, lifetime) = match find(&api, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(_busy) = Busy::take(&id) else {
        return status(
            StatusCode::LOCKED,
            "another request is adding to this upload; try again shortly",
        );
    };
    if info.result.is_some() {
        return status(StatusCode::CONFLICT, "this upload is complete");
    }
    let mut h = HeaderMap::new();
    set(&mut h, tus_resumable(), VERSION);
    match receive(&api, &f, info, offset, body).await {
        Ok(Progress::More(offset)) => {
            set(&mut h, name("upload-offset"), &offset.to_string());
            set(&mut h, name("upload-expires"), &expires(lifetime, &f));
        }
        Ok(Progress::Done(offset, done)) => {
            set(&mut h, name("upload-offset"), &offset.to_string());
            h.extend(done);
        }
        Err(r) => return r,
    }
    (StatusCode::NO_CONTENT, h).into_response()
}

/// `DELETE /uploads/<id>`: abandon an upload.
pub(crate) async fn delete(
    State(api): State<Api>,
    UrlPath(id): UrlPath<String>,
    headers: HeaderMap,
) -> Response {
    if let Err(r) = check_version(&headers) {
        return r;
    }
    let (f, _, _) = match find(&api, &id).await {
        Ok(x) => x,
        Err(r) => return r,
    };
    let Some(_busy) = Busy::take(&id) else {
        return status(
            StatusCode::LOCKED,
            "another request is adding to this upload",
        );
    };
    let _ = std::fs::remove_file(&f.part);
    let _ = std::fs::remove_file(&f.info);
    let mut h = HeaderMap::new();
    set(&mut h, tus_resumable(), VERSION);
    (StatusCode::NO_CONTENT, h).into_response()
}

enum Progress {
    /// Not all there yet: the new offset.
    More(u64),
    /// Complete and committed: the offset (the length) and the headers
    /// naming the new revision.
    Done(u64, HeaderMap),
}

/// Append `body` at `offset` (which must be where the upload ends), then
/// commit when the upload is complete.
async fn receive(
    api: &Api,
    f: &Files,
    mut info: Info,
    offset: u64,
    body: Body,
) -> Result<Progress, Response> {
    let current = offset_of(f, &info);
    if offset != current {
        let mut r = status(
            StatusCode::CONFLICT,
            &format!("Upload-Offset is {offset}, but the upload has {current} bytes: resume there"),
        );
        set(r.headers_mut(), name("upload-offset"), &current.to_string());
        return Err(r);
    }
    let mut out = tokio::fs::OpenOptions::new()
        .append(true)
        .open(&f.part)
        .await
        .map_err(|e| failure(internal(format!("opening the upload: {e}"))))?;
    let room = info.length - current;
    let added = match append_body(&mut out, body, room, None).await {
        Ok(n) => n,
        Err(Received::TooBig) => {
            return Err(status(
                StatusCode::PAYLOAD_TOO_LARGE,
                &format!("more bytes than Upload-Length ({})", info.length),
            ));
        }
        Err(Received::Failed(e)) => return Err(failure(e)),
    };
    drop(out);
    let offset = current + added;
    if offset < info.length {
        return Ok(Progress::More(offset));
    }
    // Complete: hash it, check it, commit it. Whatever happens, the bytes
    // are consumed: a failed commit removes the upload.
    let part = f.part.clone();
    let revision = off_thread(move || {
        vaultdb_write::fsx::file_rev(&part)
            .map_err(|e| internal(format!("reading the upload: {e}")))?
            .ok_or_else(|| internal("the upload's bytes are gone".into()))
    })
    .await;
    let fail = |r: Response| -> Result<Progress, Response> {
        let _ = std::fs::remove_file(&f.part);
        let _ = std::fs::remove_file(&f.info);
        Err(r)
    };
    let revision = match revision {
        Ok(r) => r,
        Err(e) => return fail(failure(e)),
    };
    if let Some(want) = &info.content_revision
        && *want != revision
    {
        return fail(failure(Failure {
            kind: crate::ops::Kind::BadRequest,
            message: format!(
                "the upload arrived as {revision}, not the content_revision {want}: nothing \
                 was written; upload it again"
            ),
        }));
    }
    let staged = Staged {
        file: f.part.clone(),
        revision,
        size: info.length,
    };
    match commit_staged(
        api,
        info.path.clone(),
        staged,
        info.expected_revision.clone(),
    )
    .await
    {
        Ok((_, headers, out)) => {
            info.result = Some(out);
            let _ = std::fs::remove_file(&f.part);
            write_info(f, &info)?;
            api.log
                .line(&format!("[uploads] committed {:?}", info.path));
            Ok(Progress::Done(offset, headers))
        }
        Err(r) => fail(r),
    }
}
