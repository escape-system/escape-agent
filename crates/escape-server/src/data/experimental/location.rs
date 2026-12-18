use axum::Json;
use axum::extract::State;
use axum::http::HeaderMap;
use axum::response::Response;
use escape_types::{ApiError, LocationRef};

use crate::AppState;
use crate::data::location;
use crate::data::no_content;
use crate::error::ErrorResponse;

/// `POST /api/location/reload`
///
/// Re-runs skill discovery and invalidates cached per-directory skills,
/// slash commands, and instruction files. A missing configuration service is the
/// documented `503` rather than a fake `204`.
pub(super) async fn reload_location(
    State(state): State<AppState>,
) -> Result<Response, ErrorResponse> {
    let config = state.config().ok_or_else(|| {
        ErrorResponse::from(ApiError::service_unavailable(
            "configuration service not available; skills were not rescanned",
        ))
    })?;
    let _skills = config.rescan_skills();
    config.invalidate_skills();
    config.invalidate_commands();
    config.invalidate_instructions();
    Ok(no_content())
}

/// `GET /api/debug/location`
pub(super) async fn debug_location(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Json<LocationRef> {
    Json(location::resolve(&state, &headers, None, None).reference())
}

/// `DELETE /api/debug/location`
///
/// Locations are resolved per request; there is no cache to evict. Reporting
/// success would pretend a state change happened.
pub(super) async fn evict_location() -> ErrorResponse {
    ApiError::new(
        501,
        "NotImplementedError",
        "there is no location cache to evict; locations are resolved per request",
    )
    .into()
}
