//! Route table for the MCP endpoints.

use axum::Router;
use axum::routing::{get, post, put as put_route};

use crate::AppState;

use super::handlers::{connect, delete, disconnect, list, put, resource};

/// Routes owned by this module.
pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/mcp", get(list))
        .route("/api/mcp/resource", get(resource))
        .route(
            "/api/experimental/mcp/{server}",
            put_route(put).delete(delete),
        )
        .route("/api/experimental/mcp/{server}/connect", post(connect))
        .route(
            "/api/experimental/mcp/{server}/disconnect",
            post(disconnect),
        )
}
