use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use axum::http::{HeaderName, Request};
use order_management::api::{AppState, build_router};
use order_management::application::OrderService;
use order_management::infrastructure::{SqliteOrderRepository, init_db};
use tokio::net::TcpListener;
use tower_http::request_id::{MakeRequestUuid, PropagateRequestIdLayer, SetRequestIdLayer};
use tower_http::trace::TraceLayer;
use tracing_subscriber::EnvFilter;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| EnvFilter::new("order_management=info,tower_http=info")),
        )
        .init();

    let database_url =
        std::env::var("DATABASE_URL").unwrap_or_else(|_| "sqlite:data/orders.db".to_string());

    let pool = init_db(&database_url)
        .await
        .context("failed to initialize database")?;

    let repo = SqliteOrderRepository::new(pool);
    let service = Arc::new(OrderService::new(repo));
    let request_id = HeaderName::from_static("x-request-id");
    let app = build_router(AppState { service })
        .layer(PropagateRequestIdLayer::new(request_id.clone()))
        .layer(SetRequestIdLayer::new(request_id, MakeRequestUuid))
        .layer(
            TraceLayer::new_for_http().make_span_with(|request: &Request<_>| {
                tracing::info_span!(
                    "http_request",
                    method = %request.method(),
                    uri = %request.uri(),
                    request_id = ?request.headers().get("x-request-id"),
                )
            }),
        );

    let addr = std::env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".to_string())
        .parse::<SocketAddr>()
        .context("BIND_ADDR must be a valid socket address")?;
    let listener = TcpListener::bind(&addr)
        .await
        .context("failed to bind address")?;
    tracing::info!("server listening on http://{addr}");

    let server =
        axum::serve(listener, app.into_make_service()).with_graceful_shutdown(shutdown_signal());

    // The 30s clock starts when the shutdown signal arrives (inside
    // `shutdown_grace_period`), not when the server starts. So normal
    // uptime is unbounded; only the drain after Ctrl-C/SIGTERM is capped.
    tokio::select! {
        result = server => result.context("server error")?,
        () = shutdown_grace_period() => {
            anyhow::bail!("server shutdown timed out after 30s");
        }
    }

    Ok(())
}

/// Waits for a shutdown signal, then gives in-flight requests 30s to drain.
async fn shutdown_grace_period() {
    shutdown_signal().await;
    tokio::time::sleep(Duration::from_secs(30)).await;
}

/// Waits for Ctrl-C, then lets in-flight requests drain before exiting.
async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let mut terminate = match signal(SignalKind::terminate()) {
            Ok(signal) => signal,
            Err(error) => {
                tracing::error!(%error, "failed to install SIGTERM handler");
                return;
            }
        };
        tokio::select! {
            result = tokio::signal::ctrl_c() => {
                if let Err(error) = result {
                    tracing::error!(%error, "failed to receive Ctrl-C");
                }
            }
            _ = terminate.recv() => {}
        }
    }
    #[cfg(not(unix))]
    if let Err(error) = tokio::signal::ctrl_c().await {
        tracing::error!(%error, "failed to receive Ctrl-C");
    }
    tracing::info!("shutdown signal received, draining connections");
}
