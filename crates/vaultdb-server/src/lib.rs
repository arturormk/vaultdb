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
//! token ([`auth`]) on every route.

pub mod auth;
pub mod core;
mod files;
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
    if let Some(w) = opts.watch {
        watch::spawn(handle.clone(), root, scan, report.dirs, w, log.clone())?;
    }
    Ok(handle)
}

/// MCP over stdin/stdout until the client disconnects.
pub async fn serve_stdio(handle: Handle, log: Log) -> Result<(), BoxError> {
    log.line("[start] MCP over stdio");
    let service = mcp::VaultMcp::new(handle, log.clone())
        .serve(rmcp::transport::stdio())
        .await?;
    service.waiting().await?;
    log.line("[stop] stdio closed");
    Ok(())
}

/// The HTTP application: `/mcp` and `/api/<operation>`.
pub fn router(handle: Handle, log: Log, token: String) -> axum::Router {
    let (h2, l2) = (handle.clone(), log.clone());
    let mcp = StreamableHttpService::new(
        move || Ok(mcp::VaultMcp::new(h2.clone(), l2.clone())),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default(),
    );
    axum::Router::new()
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
        })
        .route_service("/mcp", mcp)
        .layer(middleware::from_fn_with_state(
            Arc::new(token),
            require_token,
        ))
        .layer(middleware::from_fn(local_only))
        .layer(middleware::from_fn_with_state(log, trace))
        // Room for a 16 MB attachment as base64 inside a JSON request.
        .layer(axum::extract::DefaultBodyLimit::max(BODY_LIMIT))
}

/// Largest HTTP request body: a 16 MB file is ~21.4 MB as base64.
pub const BODY_LIMIT: usize = 24 << 20;

/// Serve HTTP on a loopback address until the process is stopped.
///
/// `token` is the bearer token every request must carry, and `token_file`
/// the file it was read from (see [`auth::load_or_create`]).
pub async fn serve_http(
    handle: Handle,
    log: Log,
    addr: SocketAddr,
    token: String,
    token_file: &Path,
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
    axum::serve(listener, router(handle, log.clone(), token))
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
}

async fn api_list() -> axum::Json<serde_json::Value> {
    axum::Json(
        serde_json::json!({ "operations": ops::OPERATIONS, "call": "POST /api/<operation> with a JSON object of arguments" }),
    )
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
    } else {
        api.core.call(move |v| ops::dispatch(v, &op, args)).await
    };
    match result {
        Ok(v) => axum::Json(v).into_response(),
        Err(f) => failure(f),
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
    let status = match f.kind {
        ops::Kind::BadRequest => StatusCode::BAD_REQUEST,
        ops::Kind::NotFound => StatusCode::NOT_FOUND,
        ops::Kind::Conflict => StatusCode::CONFLICT,
        ops::Kind::Busy => StatusCode::SERVICE_UNAVAILABLE,
        ops::Kind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
    };
    (status, axum::Json(serde_json::json!({ "error": f }))).into_response()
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

/// Every route needs `Authorization: Bearer <token>`.
async fn require_token(State(token): State<Arc<String>>, req: Request, next: Next) -> Response {
    let header = req
        .headers()
        .get("authorization")
        .and_then(|v| v.to_str().ok());
    if auth::check(header, &token) {
        next.run(req).await
    } else {
        (
            StatusCode::UNAUTHORIZED,
            [("www-authenticate", "Bearer")],
            "unauthorized: send `Authorization: Bearer <token>`; the token is in <vault>/.vaultdb/server.token",
        )
            .into_response()
    }
}

async fn trace(State(log): State<Log>, req: Request, next: Next) -> Response {
    let line = {
        let h = |n: &str| {
            req.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .to_string()
        };
        format!(
            "[http] {} {} proto={} ua={:?}",
            req.method(),
            req.uri().path(),
            h("mcp-protocol-version"),
            h("user-agent")
        )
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
