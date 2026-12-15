pub mod api;

use crate::ai::LlmRunner;
use crate::config::{AiOverrides, Config};
use crate::http::HttpClient;
use anyhow::{Context, Result};
use axum::Router;
use std::net::SocketAddr;
use std::sync::Arc;

pub struct AppState {
    pub config: Config,
    pub http: HttpClient,
    pub ai_overrides: AiOverrides,
    pub runner: Arc<dyn LlmRunner>,
}

pub fn build_router(state: Arc<AppState>) -> Router {
    api::router(state)
}

/// Serve the local UI until Ctrl-C. Refuses to bind to anything but a loopback address,
/// because the API has no authentication and can rewrite the user's data files.
pub async fn serve_ui(state: Arc<AppState>, port_override: Option<u16>, no_open: bool) -> Result<()> {
    let host = state.config.ui.host.trim();
    let host = host.trim_start_matches('[').trim_end_matches(']');
    let port = port_override.unwrap_or(state.config.ui.port);
    let addr = resolve_loopback(host, port).await?;

    let listener = tokio::net::TcpListener::bind(addr).await.with_context(|| {
        format!("Failed to bind UI server to {addr} (is another `job-hunt ui` already running?)")
    })?;
    let url = format!("http://{}", listener.local_addr()?);
    println!("job-hunt UI running at {url}  (Ctrl-C to stop)");

    if !no_open && state.config.ui.open_browser {
        // A detached thread (not a tokio blocking task) so a browser opener that never
        // returns cannot hold up shutdown.
        std::thread::spawn(move || {
            if let Err(e) = open::that(&url) {
                tracing::warn!("Could not open a browser ({e}); visit {url} manually.");
            }
        });
    }

    let router = build_router(state);
    axum::serve(listener, router)
        .with_graceful_shutdown(async {
            if let Err(e) = tokio::signal::ctrl_c().await {
                tracing::warn!("Ctrl-C handler unavailable: {e}");
                std::future::pending::<()>().await;
            }
        })
        .await
        .context("UI server error")?;
    Ok(())
}

async fn resolve_loopback(host: &str, port: u16) -> Result<SocketAddr> {
    let mut addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .with_context(|| format!("Could not resolve ui.host `{host}`"))?
        .filter(|a| a.ip().is_loopback())
        .collect();
    // Prefer IPv4 so `localhost` prints and behaves as 127.0.0.1.
    addrs.sort_by_key(|a| !a.is_ipv4());
    addrs.into_iter().next().with_context(|| {
        format!("ui.host `{host}` is not a localhost address; use 127.0.0.1")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn only_loopback_hosts_are_bindable() {
        assert!(resolve_loopback("127.0.0.1", 7474).await.is_ok());
        assert!(resolve_loopback("::1", 7474).await.is_ok());
        assert!(resolve_loopback("0.0.0.0", 7474).await.is_err());
        assert!(resolve_loopback("192.168.1.10", 7474).await.is_err());
    }
}
