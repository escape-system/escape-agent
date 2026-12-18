use axum::extract::Path as AxumPath;
use escape_types::ApiError;
use serde_json::json;

use crate::error::ErrorResponse;

/// `GET /api/experimental/media/{hash}`
///
/// Media blobs live in the store's session-blob table upstream; this server
/// has no blob API, so no hash can be served. Answering `404` is the truthful
/// result, and the route exists so clients fail fast instead of retrying.
pub(super) async fn media(AxumPath(hash): AxumPath<String>) -> ErrorResponse {
    ApiError::not_found(
        "FileNotFoundError",
        format!("Media blob not found: {hash} (this server has no media blob store)"),
    )
    .with("path", json!(format!("/api/experimental/media/{hash}")))
    .into()
}

/// `POST /api/experimental/client-mcp/token`
///
/// The client MCP tunnel (`GET /api/experimental/client-mcp`) is not
/// implemented; minting a ticket would hand out an unusable credential.
pub(super) async fn client_mcp_token() -> ErrorResponse {
    ApiError::service_unavailable("client MCP tunnel not available").into()
}

/// `POST /api/debug/heap-dump`
pub(super) async fn heap_dump() -> ErrorResponse {
    ApiError::new(
        501,
        "NotImplementedError",
        "heap dumps are not implemented for this native server",
    )
    .into()
}

/// `GET /api/experimental/migration/v1`
///
/// Reading v1 data is out of scope (docs/16-roadmap.md); no migration state is
/// invented.
pub(super) async fn migration_status() -> ErrorResponse {
    ApiError::new(
        501,
        "NotImplementedError",
        "the legacy v1 migration scan is not implemented; this server reads no v1 data",
    )
    .into()
}
