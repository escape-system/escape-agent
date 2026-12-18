use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, Extension};
use axum::routing::{get, post};

use super::watch::{DEFAULT_WATCH_INTERVAL, WatchConfig};
use super::write::MAX_WRITE_BYTES;
use super::{generate, location, unavailable, watch, write};
use crate::AppState;

/// `data::experimental` route table.
///
/// The caller merges this into the protected router; it is not an
/// `AppState`-owning router by itself.
pub fn routes() -> Router<AppState> {
    routes_with_watch_interval(DEFAULT_WATCH_INTERVAL)
}

/// Route table with a caller-chosen watch poll interval (tests use a short
/// interval; production uses `DEFAULT_WATCH_INTERVAL`).
pub fn routes_with_watch_interval(interval: Duration) -> Router<AppState> {
    let interval = interval.max(Duration::from_millis(10));
    Router::new()
        .route("/api/location/reload", post(location::reload_location))
        .route("/api/experimental/fs/write", post(write::write_file))
        .route(
            "/api/experimental/fs/watch",
            post(watch::watch_file).delete(watch::unwatch_file),
        )
        .route("/api/experimental/media/{hash}", get(unavailable::media))
        .route(
            "/api/experimental/client-mcp/token",
            post(unavailable::client_mcp_token),
        )
        .route("/api/experimental/generate", post(generate::generate_text))
        .route(
            "/api/experimental/generate/text",
            post(generate::generate_text),
        )
        .route(
            "/api/experimental/generate/image",
            post(generate::generate_image),
        )
        .route(
            "/api/experimental/generate/decisions",
            post(generate::generate_decisions),
        )
        .route(
            "/api/session/{sid}/generate",
            post(generate::generate_session_text),
        )
        .route(
            "/api/debug/location",
            get(location::debug_location).delete(location::evict_location),
        )
        .route("/api/debug/heap-dump", post(unavailable::heap_dump))
        .route(
            "/api/experimental/migration/v1",
            get(unavailable::migration_status),
        )
        .layer(Extension(WatchConfig { interval }))
        .layer(DefaultBodyLimit::max(MAX_WRITE_BYTES))
}
