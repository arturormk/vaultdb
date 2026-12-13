//! mcp-lab: VaultDB over MCP with `rmcp` (spike 5).
//!
//!     mcp-lab stdio <vault> [--log FILE]              MCP over stdio
//!     mcp-lab http  <vault> [--port N] [--log FILE]   MCP (streamable HTTP) at /mcp,
//!                                                     plain JSON API at /api/*
//!
//! Both modes share one engine core (`core.rs`). Logs go to FILE or stderr,
//! never stdout (stdout is the stdio transport).

mod core;
mod server;

use std::sync::{Arc, Mutex};

use axum::extract::{Request, State};
use axum::middleware::{self, Next};
use axum::response::Response;
use axum::routing::{get, post};
use rmcp::ServiceExt;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use serde::Deserialize;
use server::{Log, VaultMcp, log};

type R<T> = Result<T, Box<dyn std::error::Error>>;

struct Args {
    mode: String,
    vault: String,
    port: u16,
    log: Option<String>,
}

fn args() -> R<Args> {
    let mut pos = Vec::new();
    let (mut port, mut logf) = (8765, None);
    let mut it = std::env::args().skip(1);
    while let Some(x) = it.next() {
        match x.as_str() {
            "--port" => port = it.next().ok_or("--port needs a value")?.parse()?,
            "--log" => logf = Some(it.next().ok_or("--log needs a value")?),
            _ => pos.push(x),
        }
    }
    let [mode, vault] = <[String; 2]>::try_from(pos)
        .map_err(|_| "usage: mcp-lab stdio|http <vault> [--port N] [--log FILE]")?;
    Ok(Args {
        mode,
        vault,
        port,
        log: logf,
    })
}

#[derive(Clone)]
struct Api {
    core: core::Handle,
    log: Log,
}

#[derive(Deserialize)]
struct QueryBody {
    sql: String,
    limit: Option<i64>,
}

/// The non-MCP interface, on the same core: C19 in practice.
async fn api_query(
    State(api): State<Api>,
    axum::Json(b): axum::Json<QueryBody>,
) -> Result<axum::Json<core::QueryResult>, (axum::http::StatusCode, String)> {
    log(&api.log, &format!("[api] query {:?}", b.sql));
    let limit = b.limit.unwrap_or(100).clamp(1, 1000) as usize;
    api.core
        .call(move |c| c.query(&b.sql, limit))
        .await
        .map(axum::Json)
        .map_err(|e| (axum::http::StatusCode::BAD_REQUEST, e))
}

async fn api_info(
    State(api): State<Api>,
) -> Result<axum::Json<core::VaultInfo>, (axum::http::StatusCode, String)> {
    api.core
        .call(|c| c.info())
        .await
        .map(axum::Json)
        .map_err(|e| (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e))
}

/// Is this `Host` or `Origin` value a loopback address (any port)?
fn loopback(value: &str) -> bool {
    let v = value.split_once("://").map_or(value, |(_, rest)| rest);
    let host = if let Some(rest) = v.strip_prefix('[') {
        rest.split(']').next().unwrap_or("")
    } else {
        v.split(':').next().unwrap_or("")
    };
    matches!(host, "localhost" | "127.0.0.1" | "::1")
}

/// DNS-rebinding protection for every route, not only `/mcp` (§27): the `Host`
/// must be loopback, and an `Origin`, if present, too.
async fn local_only(req: Request, next: Next) -> Response {
    let allowed = {
        let header = |n: &str| req.headers().get(n).and_then(|v| v.to_str().ok());
        header("host").is_some_and(loopback) && header("origin").is_none_or(loopback)
    };
    if allowed {
        next.run(req).await
    } else {
        axum::response::IntoResponse::into_response((
            axum::http::StatusCode::FORBIDDEN,
            "forbidden: VaultDB accepts local requests only",
        ))
    }
}

/// Log every HTTP request with the headers that tell which client and protocol it is.
async fn trace(State(lg): State<Log>, req: Request, next: Next) -> Response {
    let line = {
        let h = |n: &str| {
            req.headers()
                .get(n)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("-")
                .to_string()
        };
        format!(
            "[http] {} {} proto={} session={} ua={:?} accept={:?}",
            req.method(),
            req.uri().path(),
            h("mcp-protocol-version"),
            h("mcp-session-id"),
            h("user-agent"),
            h("accept")
        )
    };
    let res = next.run(req).await;
    log(&lg, &format!("{line} -> {}", res.status()));
    res
}

#[tokio::main]
async fn main() -> R<()> {
    let a = args()?;
    let lg: Log = Arc::new(Mutex::new(match &a.log {
        Some(f) => Box::new(
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(f)?,
        ),
        None => Box::new(std::io::stderr()),
    }));
    let core = core::start(std::path::Path::new(&a.vault))?;
    match a.mode.as_str() {
        "stdio" => {
            log(&lg, "[start] stdio");
            let service = VaultMcp::new(core, lg.clone())
                .serve(rmcp::transport::stdio())
                .await?;
            service.waiting().await?;
            log(&lg, "[stop] stdio");
        }
        "http" => {
            let (c2, l2) = (core.clone(), lg.clone());
            let mcp = StreamableHttpService::new(
                move || Ok(VaultMcp::new(c2.clone(), l2.clone())),
                Arc::new(LocalSessionManager::default()),
                StreamableHttpServerConfig::default(),
            );
            let api = Api {
                core,
                log: lg.clone(),
            };
            let app = axum::Router::new()
                .route("/api/query", post(api_query))
                .route("/api/info", get(api_info))
                .with_state(api)
                .route_service("/mcp", mcp)
                .layer(middleware::from_fn(local_only))
                .layer(middleware::from_fn_with_state(lg.clone(), trace));
            let listener = tokio::net::TcpListener::bind(("127.0.0.1", a.port)).await?;
            log(
                &lg,
                &format!("[start] http on http://{}/mcp", listener.local_addr()?),
            );
            axum::serve(listener, app).await?;
        }
        m => return Err(format!("unknown mode {m:?}").into()),
    }
    Ok(())
}
