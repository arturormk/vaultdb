//! VaultDB served to programs and agents (§25, §27; D5):
//!
//! - MCP over stdio ([`serve_stdio`]) or streamable HTTP at `/mcp`;
//! - a JSON API at `POST /api/<operation>` with the same operations and
//!   arguments as the MCP tools ([`ops`]);
//! - `GET /files/<path>`: a file's bytes, or a scaled image ([`files`]);
//! - a file watcher keeping the index current ([`watch`]).
//!
//! HTTP listens on loopback only, refuses requests whose `Host` (or `Origin`)
//! is not a loopback name (DNS rebinding), and requires the vault's bearer
//! token ([`auth`]) on every route. The one exception: `GET`/`HEAD
//! /files/<path>` with a signed link made by `sign_url` ([`links`]).
//!
//! Behind LoginProxy, the same application is also served on a Unix socket
//! only LoginProxy can reach ([`gateway`], [`serve_gateway`]): there the
//! identity LoginProxy forwards takes the token's place.

pub mod auth;
pub mod core;
mod files;
pub mod gateway;
pub mod links;
pub mod log;
pub mod mcp;
pub mod ops;
mod tus;
pub mod watch;

use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use axum::extract::{Path as UrlPath, Request, State};
use axum::http::StatusCode;
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, options, post};
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};

pub use crate::core::Handle;
pub use crate::log::Log;
pub use crate::watch::WatchOptions;
pub use vaultdb_engine::Options;

pub type BoxError = Box<dyn std::error::Error + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct ServeOptions {
    pub vault: Options,
    /// None: no watching (the index is synced at start only).
    pub watch: Option<WatchOptions>,
}

/// Open the vault on the engine thread and start the watcher.
pub fn start(root: &Path, opts: ServeOptions, log: &Log) -> Result<Handle, BoxError> {
    let scan = opts.vault.scan.clone();
    let (handle, root, report) = core::start(root, opts.vault)?;
    log.line(&format!(
        "[start] {} files, {} notes indexed ({} ms)",
        report.files, report.documents, report.elapsed_ms
    ));
    for e in &report.errors {
        log.line(&format!("[start] warning: {e}"));
    }
    spawn_checkpointer(&handle, log)?;
    if let Some(w) = opts.watch {
        watch::spawn(handle.clone(), root, scan, report.dirs, w, log.clone())?;
    }
    Ok(handle)
}

/// How often the index's write-ahead log is copied into the index file.
const CHECKPOINT_EVERY: std::time::Duration = std::time::Duration::from_secs(1);
/// Past this many pages (16 MB at 4 KB a page) the log is emptied, holding
/// writes back for a moment; below it, checkpoints never hold them.
const CHECKPOINT_LIMIT: i64 = 4096;

/// Checkpoint the index on a thread of its own, with its own connection,
/// instead of inside whichever write fills the log (which then waited
/// 10–60 ms for the index file to reach the disk).
fn spawn_checkpointer(handle: &Handle, log: &Log) -> Result<(), BoxError> {
    let path = handle
        .call_blocking(|v| v.defer_checkpoints())
        .ok_or("the engine stopped")??;
    let ck = vaultdb_index::Checkpointer::open(&path)?;
    let log = log.clone();
    std::thread::Builder::new()
        .name("vaultdb-checkpoint".into())
        .spawn(move || {
            let mut failing = false;
            loop {
                std::thread::sleep(CHECKPOINT_EVERY);
                match ck.run(CHECKPOINT_LIMIT) {
                    Ok(_) => failing = false,
                    // Said once, not every second.
                    Err(e) if !failing => {
                        failing = true;
                        log.line(&format!("[index] checkpoint failed: {e} (will retry)"));
                    }
                    Err(_) => {}
                }
            }
        })?;
    Ok(())
}

/// MCP over stdin/stdout until the client disconnects.
pub async fn serve_stdio(handle: Handle, log: Log) -> Result<(), BoxError> {
    log.line("[start] MCP over stdio");
    let service = mcp::VaultMcp::new(handle, log.clone(), None)
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    log.line("[stop] stdio closed");
    Ok(())
}

/// Who may use an HTTP listener.
#[derive(Debug, Clone)]
pub enum Gate {
    /// The loopback listener: the vault's bearer token on every request (D11).
    Token(String),
    /// The gateway socket: the identity LoginProxy forwards (D38).
    LoginProxy,
}

/// The HTTP application: `/mcp`, `/api/<operation>`, `/files`, `/uploads`.
/// `links` signs and checks links to files.
pub fn router(handle: Handle, log: Log, token: String, links: links::Links) -> axum::Router {
    router_for(handle, log, Gate::Token(token), links)
}

/// [`router`] for either kind of listener. Behind LoginProxy the `Host` is
/// the public name, so neither VaultDB's loopback check nor rmcp's own
/// applies: LoginProxy and NGINX decide which names reach the vault.
pub fn router_for(handle: Handle, log: Log, gate: Gate, links: links::Links) -> axum::Router {
    let gateway = matches!(gate, Gate::LoginProxy);
    let links = Arc::new(links);
    let (h2, l2, k2) = (handle.clone(), log.clone(), links.clone());
    let mut mcp_config = StreamableHttpServerConfig::default();
    if gateway {
        mcp_config = mcp_config.disable_allowed_hosts();
    }
    let mcp = StreamableHttpService::new(
        move || Ok(mcp::VaultMcp::new(h2.clone(), l2.clone(), Some(k2.clone()))),
        Arc::new(LocalSessionManager::default()),
        mcp_config,
    );
    let app = axum::Router::new()
        .route("/api", get(api_list))
        .route("/api/{op}", post(api_call))
        .route("/files/{*path}", get(files::get_file).put(files::put_file))
        .route("/uploads", post(tus::create).merge(options(tus::options)))
        .route(
            "/uploads/{id}",
            get(tus::get)
                .head(tus::head)
                .patch(tus::patch)
                .delete(tus::delete),
        )
        .with_state(Api {
            core: handle,
            log: log.clone(),
            links: Some(links.clone()),
        })
        .merge(
            axum::Router::new()
                .route_service("/mcp", mcp)
                .layer(middleware::from_fn(session_closed)),
        )
        .layer(middleware::from_fn_with_state(
            Arc::new(Access { gate, links }),
            require_access,
        ));
    let app = if gateway {
        app
    } else {
        app.layer(middleware::from_fn(local_only))
    };
    app.layer(middleware::from_fn_with_state(
        Trace { log, gateway },
        trace,
    ))
    // Room for a 16 MB attachment as base64 inside a JSON request.
    .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT))
}

/// Largest HTTP request body: a 16 MB file is ~21.4 MB as base64.
pub const BODY_LIMIT: usize = 24 << 20;

/// Serve HTTP to LoginProxy on a Unix socket at `path` until the process is
/// stopped (D38). Requests are authenticated by LoginProxy; the identity it
/// forwards takes the place of the token. `public_url` (such as
/// `https://vault.example.org`) makes the links `sign_url` returns here
/// absolute; without it they are relative to wherever LoginProxy serves
/// the vault.
#[cfg(unix)]
pub async fn serve_gateway(
    handle: Handle,
    log: Log,
    path: &Path,
    link_key: [u8; 32],
    public_url: Option<&str>,
) -> Result<(), BoxError> {
    let std_listener = gateway::listen(path)?;
    let _remove_on_stop = gateway::SocketFile(path.to_path_buf());
    std_listener.set_nonblocking(true)?;
    let listener = tokio::net::UnixListener::from_std(std_listener)?;
    log.line(&format!(
        "[start] behind LoginProxy at unix:{} (mode {:o}): MCP at /mcp, JSON API at /api; \
         LoginProxy authenticates every request",
        path.display(),
        gateway::SOCKET_MODE
    ));
    let base = public_url.unwrap_or("").trim_end_matches('/').to_string();
    let links = links::Links::new(link_key, base);
    axum::serve(
        listener,
        router_for(handle, log.clone(), Gate::LoginProxy, links),
    )
    .with_graceful_shutdown(async {
        let _ = tokio::signal::ctrl_c().await;
    })
    .await?;
    log.line("[stop] gateway");
    Ok(())
}

/// Serve HTTP on a loopback address until the process is stopped.
///
/// `token` is the bearer token every request must carry, and `token_file`
/// the file it was read from (see [`auth::load_or_create`]); `link_key`
/// signs links to files ([`auth::link_key`]).
pub async fn serve_http(
    handle: Handle,
    log: Log,
    addr: SocketAddr,
    token: String,
    token_file: &Path,
    link_key: [u8; 32],
) -> Result<(), BoxError> {
    if !addr.ip().is_loopback() {
        return Err(format!(
            "refusing to listen on {addr}: VaultDB serves loopback addresses only"
        )
        .into());
    }
    let listener = tokio::net::TcpListener::bind(addr).await?;
    let bound = listener.local_addr()?;
    log.line(&format!(
        "[start] MCP at http://{bound}/mcp, JSON API at http://{bound}/api"
    ));
    log.line(&format!(
        "[start] HTTP clients must send `Authorization: Bearer <token>`; the token is in {}",
        token_file.display()
    ));
    for line in auth::client_help(&format!("http://{bound}/mcp"), token_file) {
        log.line(&format!("[help] {line}"));
    }
    let links = links::Links::new(link_key, format!("http://{bound}"));
    axum::serve(listener, router(handle, log.clone(), token, links))
        .with_graceful_shutdown(async {
            let _ = tokio::signal::ctrl_c().await;
        })
        .await?;
    log.line("[stop] http");
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Api {
    core: Handle,
    log: Log,
    links: Option<Arc<links::Links>>,
}

/// What `require_access` accepts: the token or LoginProxy's identity
/// (by [`Gate`]), or a signed link to a file.
struct Access {
    gate: Gate,
    links: Arc<links::Links>,
}

/// Make a signed link: the path checked on the engine thread, then signed.
/// Over stdio there is no HTTP server for a link to reach.
pub(crate) async fn sign_url(
    core: &Handle,
    links: Option<&links::Links>,
    a: ops::SignUrlArgs,
) -> ops::Res<ops::SignUrlOut> {
    let Some(links) = links else {
        return Err(ops::Failure {
            kind: ops::Kind::BadRequest,
            message: "links need the HTTP server: run `vaultdb serve --port N`".into(),
        });
    };
    let grant = core.call(move |v| ops::sign_url_check(v, &a)).await?;
    let (relative_url, url) = links.sign(&grant);
    Ok(ops::SignUrlOut {
        url,
        relative_url,
        expires: links::iso_utc(grant.exp),
        path: grant.path,
    })
}

async fn api_list() -> axum::Json<serde_json::Value> {
    axum::Json(serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "operations": ops::OPERATIONS,
        "call": "POST /api/<operation> with a JSON object of arguments",
    }))
}

async fn api_call(
    State(api): State<Api>,
    UrlPath(op): UrlPath<String>,
    body: Option<axum::Json<serde_json::Value>>,
) -> Response {
    let args = body.map(|b| b.0).unwrap_or_else(|| serde_json::json!({}));
    api.log.line(&format!("[api] {op}"));
    let result = if op == "read_file" {
        read_file(&api, args).await
    } else if op == "changes" {
        match serde_json::from_value(args) {
            Ok(a) => changes(&api.core, a).await.and_then(|o| {
                serde_json::to_value(o).map_err(|e| ops::Failure {
                    kind: ops::Kind::Internal,
                    message: e.to_string(),
                })
            }),
            Err(e) => Err(ops::Failure {
                kind: ops::Kind::BadRequest,
                message: format!("invalid arguments: {e}"),
            }),
        }
    } else if op == "sign_url" {
        match serde_json::from_value(args) {
            Ok(a) => sign_url(&api.core, api.links.as_deref(), a)
                .await
                .and_then(|o| {
                    serde_json::to_value(o).map_err(|e| ops::Failure {
                        kind: ops::Kind::Internal,
                        message: e.to_string(),
                    })
                }),
            Err(e) => Err(ops::Failure {
                kind: ops::Kind::BadRequest,
                message: format!("invalid arguments: {e}"),
            }),
        }
    } else {
        let (result, copies) = api
            .core
            .call(move |v| {
                v.take_conflict_copies();
                let r = ops::dispatch(v, &op, args);
                (r, v.take_conflict_copies())
            })
            .await;
        return match result {
            Ok(v) => axum::Json(v).into_response(),
            Err(f) => failure_with(f, copies),
        };
    };
    match result {
        Ok(v) => axum::Json(v).into_response(),
        Err(f) => failure(f),
    }
}

/// `changes` with a long poll: while nothing is new, wait for the engine's
/// next sync (after a write, or the watcher's) and look again, until `wait`
/// runs out. Waiting holds no engine time. Changes another process recorded
/// show up when this server's watcher syncs; without a watcher the log is
/// read again every 2 s.
pub(crate) async fn changes(core: &Handle, a: ops::ChangesArgs) -> ops::Res<ops::ChangesOut> {
    let wait = ops::wait_of(&a)?;
    let deadline = tokio::time::Instant::now() + wait;
    let mut syncs = core.syncs();
    loop {
        // Mark the current sync seen before reading, so one that lands
        // between the read and the wait still wakes us.
        syncs.borrow_and_update();
        let args = a.clone();
        let out = core.call(move |v| ops::changes(v, args)).await?;
        let now = tokio::time::Instant::now();
        if !out.changes.is_empty() || out.reset || a.since.is_none() || now >= deadline {
            return Ok(out);
        }
        let nap = (deadline - now).min(std::time::Duration::from_secs(2));
        // If the engine stopped, no sync will come: wait out the nap.
        if let Ok(Err(_)) = tokio::time::timeout(nap, syncs.changed()).await {
            tokio::time::sleep(nap).await;
        }
    }
}

/// `read_file` checks the path on the engine thread, then decodes and scales
/// off it, so a large image does not hold up other calls.
async fn read_file(api: &Api, args: serde_json::Value) -> ops::Res<serde_json::Value> {
    let a: ops::ReadFileArgs = serde_json::from_value(args).map_err(|e| ops::Failure {
        kind: ops::Kind::BadRequest,
        message: format!("invalid arguments: {e}"),
    })?;
    let (a, file) = api
        .core
        .call(move |v| ops::read_file_ref(v, &a).map(|f| (a, f)))
        .await?;
    let out = off_thread(move || ops::read_file_finish(&file, &a).map(|x| x.0)).await?;
    serde_json::to_value(out).map_err(|e| ops::Failure {
        kind: ops::Kind::Internal,
        message: e.to_string(),
    })
}

/// Run blocking work (reading, decoding) on Tokio's blocking pool.
pub(crate) async fn off_thread<T: Send + 'static>(
    f: impl FnOnce() -> ops::Res<T> + Send + 'static,
) -> ops::Res<T> {
    // One file read or image decode per CPU at a time: a decode may take
    // hundreds of MB, so a burst of requests must queue, not run at once.
    static WORKERS: std::sync::LazyLock<tokio::sync::Semaphore> = std::sync::LazyLock::new(|| {
        tokio::sync::Semaphore::new(std::thread::available_parallelism().map_or(2, |n| n.get()))
    });
    let _permit = WORKERS.acquire().await.map_err(|e| ops::Failure {
        kind: ops::Kind::Internal,
        message: e.to_string(),
    })?;
    tokio::task::spawn_blocking(f).await.unwrap_or_else(|e| {
        Err(ops::Failure {
            kind: ops::Kind::Internal,
            message: format!("worker failed: {e}"),
        })
    })
}

/// An operation's failure as an HTTP response: `{"error": {kind, message}}`.
pub(crate) fn failure(f: ops::Failure) -> Response {
    failure_with(f, Vec::new())
}

/// [`failure`], naming the conflict copies the failed call made.
pub(crate) fn failure_with(f: ops::Failure, copies: Vec<vaultdb_engine::ConflictCopy>) -> Response {
    let status = match f.kind {
        ops::Kind::BadRequest => StatusCode::BAD_REQUEST,
        ops::Kind::NotFound => StatusCode::NOT_FOUND,
        ops::Kind::Conflict => StatusCode::CONFLICT,
        ops::Kind::Busy => StatusCode::SERVICE_UNAVAILABLE,
        ops::Kind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, axum::Json(ops::error_json(&f, copies))).into_response()
}

/// Is this `Host` or `Origin` value a loopback name (any port)?
fn loopback(value: &str) -> bool {
    let v = value.split_once("://").map_or(value, |(_, rest)| rest);
    let host = if let Some(rest) = v.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        v.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// DNS-rebinding protection on every route (§27).
async fn local_only(req: Request, next: Next) -> Response {
    let allowed = {
        let header = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok());
        header("host").is_some_and(loopback) && header("origin").is_none_or(loopback)
    };
    if allowed {
        next.run(req).await
    } else {
        (
            StatusCode::FORBIDDEN,
            "forbidden: VaultDB accepts local requests only",
        )
            .into_response()
    }
}

/// A closed MCP session (`DELETE /mcp`) answers 204, not rmcp's 202. The
/// spec names no status for it, and the official Python SDK warns
/// "Session termination failed: 202" on anything but 200 or 204.
async fn session_closed(req: Request, next: Next) -> Response {
    let delete = req.method() == axum::http::Method::DELETE;
    let mut resp = next.run(req).await;
    if delete && resp.status() == StatusCode::ACCEPTED {
        *resp.status_mut() = StatusCode::NO_CONTENT;
        *resp.body_mut() = axum::body::Body::empty();
    }
    resp
}

/// Every route needs `Authorization: Bearer <token>` (loopback) or an
/// identity forwarded by LoginProxy (gateway socket); without either, a
/// signed link may read a file.
async fn require_access(State(access): State<Arc<Access>>, req: Request, next: Next) -> Response {
    match &access.gate {
        Gate::Token(token) => {
            let header = req
                .headers()
                .get("authorization")
                .and_then(|v| v.to_str().ok());
            if auth::check(header, token) {
                return next.run(req).await;
            }
            // A wrong token is refused, not rescued by a link.
            if header.is_none()
                && let Some(checked) = signed_link(&access.links, &req)
            {
                return match checked {
                    Ok(()) => next.run(req).await,
                    Err(refusal) => refusal,
                };
            }
            (
                StatusCode::UNAUTHORIZED,
                [("www-authenticate", "Bearer")],
                "unauthorized: send `Authorization: Bearer <token>`; the token is in <vault>/.vaultdb/server.token",
            )
                .into_response()
        }
        Gate::LoginProxy => match gateway::identity(req.headers()) {
            Ok(_) => next.run(req).await,
            Err(gateway::Refused::Anonymous) => match signed_link(&access.links, &req) {
                Some(Ok(())) => next.run(req).await,
                Some(Err(refusal)) => refusal,
                None => (
                    StatusCode::UNAUTHORIZED,
                    "unauthorized: sign in through LoginProxy (VaultDB's application there \
                     should have `authentication: required`)",
                )
                    .into_response(),
            },
            Err(gateway::Refused::Malformed(name)) => (
                StatusCode::BAD_REQUEST,
                format!("bad request: malformed {name} header from LoginProxy"),
            )
                .into_response(),
        },
    }
}

/// A signed link: `GET`/`HEAD /files/<path>` with `sig=` in the query.
/// `None` when the request is not one; otherwise whether it is valid.
fn signed_link(links: &links::Links, req: &Request) -> Option<Result<(), Response>> {
    let reading = matches!(
        *req.method(),
        axum::http::Method::GET | axum::http::Method::HEAD
    );
    let raw = req.uri().path().strip_prefix("/files/")?;
    let query = req.uri().query()?;
    if !reading || !query.split('&').any(|p| p.starts_with("sig=")) {
        return None;
    }
    Some(match links.verify(raw, query, links::now()) {
        Ok(_) => Ok(()),
        Err(links::Refused::Expired) => Err((
            StatusCode::FORBIDDEN,
            "this link has expired: ask for a new one (sign_url)",
        )
            .into_response()),
        Err(_) => Err((
            StatusCode::FORBIDDEN,
            "this link is not valid: it was changed, or made with another key",
        )
            .into_response()),
    })
}

#[derive(Clone)]
struct Trace {
    log: Log,
    /// Behind LoginProxy: name the user in each line.
    gateway: bool,
}

async fn trace(State(Trace { log, gateway }): State<Trace>, req: Request, next: Next) -> Response {
    let line = {
        let h = |n: &str| {
            req.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .to_string()
        };
        let mut line = format!(
            "[http] {} {} proto={} ua={:?}",
            req.method(),
            req.uri().path(),
            h("mcp-protocol-version"),
            h("user-agent")
        );
        // Only the gateway's identity headers can be believed; on the
        // loopback listener anyone could send them.
        if gateway {
            match gateway::identity(req.headers()) {
                Ok(id) => line.push_str(&format!(" user={} via={}", id.user, id.credential)),
                Err(_) => line.push_str(" user=-"),
            }
        }
        line
    };
    let res = next.run(req).await;
    log.line(&format!("{line} -> {}", res.status()));
    res
}

#[cfg(test)]
mod tests {
    #[test]
    fn loopback_names() {
        for ok in [
            "localhost",
            "localhost:8765",
            "127.0.0.1:1",
            "[::1]:80",
            "http://localhost:3000",
        ] {
            assert!(super::loopback(ok), "{ok}");
        }
        for bad in [
            "evil.com",
            "localhost.evil.com",
            "127.0.0.2",
            "http://evil.com:80",
            "",
        ] {
            assert!(!super::loopback(bad), "{bad}");
        }
    }
}
