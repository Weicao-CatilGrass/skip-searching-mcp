#![doc = include_str!("../README.md")]
#![deny(warnings)]
#![deny(rust_2018_idioms)]
#![deny(clippy::pedantic)]
#![deny(clippy::nursery)]
// Tool output is assembled into one growing String; fmt::Write would obscure the
// format strings for no meaningful gain on a single-shot response.
#![allow(clippy::format_push_string)]
// Read guards are deliberately scoped to a synchronous block that borrows file
// metadata; tightening them would only add intermediate bindings.
#![allow(clippy::significant_drop_tightening)]
// The tool macro requires `async fn`, but a few tools do no awaiting.
#![allow(clippy::unused_async)]
// rmcp's #[tool_handler] generates async trait methods that do no awaiting.
#![allow(clippy::unused_async_trait_impl)]
// The module split is for readability; crate visibility is stated explicitly even
// though a binary crate has no external API.
#![allow(clippy::redundant_pub_crate)]

pub(crate) mod catalog;
pub(crate) mod progress;
pub(crate) mod query;
pub(crate) mod tools;

use std::path::PathBuf;
use std::sync::{Arc, RwLock};

use anyhow::{Context, Result, anyhow};
use arg_picker::Picker;
use arg_picker::consts::UNMATCHED;
use arg_picker::macros::arg;
use axum::Router;
use axum::http::{StatusCode, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use rmcp::transport::streamable_http_server::session::local::LocalSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use tokio::net::TcpListener;

use catalog::{Catalog, initial_index, simplify_path, spawn_watcher};
use tools::SkipServer;

const DEFAULT_PORT: u16 = 8766;
const USAGE: &str = "usage: skip-mcp [directory] [--port <port>]";

#[derive(Clone)]
struct Args {
    root: PathBuf,
    port: u16,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    let args = parse_args()?;
    let root = simplify_path(
        args.root
            .canonicalize()
            .with_context(|| format!("cannot resolve root: {}", args.root.display()))?,
    );
    if !root.is_dir() {
        return Err(anyhow!("not a directory: {}", root.display()));
    }

    let store: Arc<RwLock<Catalog>> = Arc::new(RwLock::new(Catalog::default()));
    tokio::spawn(initial_index(store.clone(), root.clone()));
    let _watcher = spawn_watcher(store.clone(), root.clone())?;

    let server_root = Arc::new(root.clone());
    let factory_store = store.clone();
    let factory_root = server_root.clone();
    let config = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_json_response(true);
    let service = StreamableHttpService::new(
        move || {
            Ok(SkipServer {
                store: factory_store.clone(),
                root: factory_root.clone(),
            })
        },
        LocalSessionManager::default().into(),
        config,
    );

    let router = Router::new()
        .route("/", get(root_page))
        .nest_service("/mcp", service)
        .layer(middleware::from_fn(loopback_guard));

    let listener = TcpListener::bind(("127.0.0.1", args.port)).await?;
    eprintln!(
        "skip-mcp: indexing {} -> http://127.0.0.1:{}/mcp",
        root.display(),
        args.port
    );
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown_signal())
        .await?;
    Ok(())
}

async fn shutdown_signal() {
    let _ = tokio::signal::ctrl_c().await;
}

async fn root_page() -> &'static str {
    "skip-mcp: Streamable HTTP endpoint at /mcp\n"
}

fn parse_args() -> Result<Args> {
    let (root, port, unmatched) = Picker::from_args_skip(1)
        .pick(arg![Option<String>])
        .or_default()
        .pick(arg![port: Option<String>])
        .or_default()
        .pick(&UNMATCHED)
        .unwrap();

    if !unmatched.is_empty() {
        let extras = unmatched
            .iter()
            .map(|entry| entry.raw.as_str())
            .collect::<Vec<_>>()
            .join(" ");
        return Err(anyhow!("unexpected arguments: {extras}\n{USAGE}"));
    }

    let root = root.filter(|value| !value.trim().is_empty());
    let root = root.map_or_else(|| PathBuf::from("."), PathBuf::from);

    let port = match port {
        Some(value) => value
            .parse::<u16>()
            .map_err(|_| anyhow!("invalid --port value: {value}\n{USAGE}"))?,
        None => DEFAULT_PORT,
    };

    Ok(Args { root, port })
}

async fn loopback_guard(request: axum::extract::Request, next: Next) -> Response {
    let host_ok = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_loopback_host);
    let origin_ok = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|value| value.to_str().ok())
        .is_none_or(is_loopback_origin);
    if host_ok && origin_ok {
        next.run(request).await
    } else {
        (StatusCode::FORBIDDEN, "loopback only").into_response()
    }
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.trim();
    host == "127.0.0.1"
        || host == "localhost"
        || host == "[::1]"
        || host.starts_with("127.0.0.1:")
        || host.starts_with("localhost:")
        || host.starts_with("[::1]:")
}

fn is_loopback_origin(origin: &str) -> bool {
    let origin = origin.trim();
    origin.is_empty()
        || origin.starts_with("http://127.0.0.1")
        || origin.starts_with("http://localhost")
        || origin.starts_with("https://127.0.0.1")
        || origin.starts_with("https://localhost")
        || origin.starts_with("http://[::1]")
        || origin.starts_with("https://[::1]")
}

#[cfg(test)]
#[allow(clippy::wildcard_imports)]
mod tests {
    use super::*;

    #[test]
    fn validates_loopback() {
        assert!(is_loopback_host("127.0.0.1:8766"));
        assert!(is_loopback_host("localhost:8766"));
        assert!(!is_loopback_host("192.168.1.10:8766"));
        assert!(is_loopback_origin("http://localhost:3000"));
        assert!(!is_loopback_origin("https://example.com"));
    }
}
