//! Workspace manifest summary route (`docs/34-mission-runtime.md` §6.1,
//! §8.1): `GET /api/workspace`.

use axum::Json;
use axum::Router;
use axum::extract::State;
use axum::routing::get;
use escape_config::{WorkspaceManifest, load_workspace_manifest};
use escape_types::ApiError;

use crate::AppState;
use crate::error::ErrorResponse;

/// Workspace manifest route table merged into the protected router.
pub fn routes() -> Router<AppState> {
    Router::new().route("/api/workspace", get(workspace))
}

/// `GET /api/workspace`
///
/// Returns the effective manifest summary envelope discovered from the
/// server directory. An absent manifest is a valid `200` default envelope
/// (`present: false`); an invalid manifest is a structured `500`
/// `WorkspaceManifestError` carrying the validation message.
pub async fn workspace(
    State(state): State<AppState>,
) -> Result<Json<WorkspaceManifest>, ErrorResponse> {
    match load_workspace_manifest(state.directory()) {
        Ok(manifest) => Ok(Json(manifest)),
        Err(error) => {
            tracing::warn!(
                directory = %state.directory().display(),
                %error,
                "workspace manifest is invalid"
            );
            Err(ErrorResponse::from(ApiError::new(
                500,
                "WorkspaceManifestError",
                error.to_string(),
            )))
        }
    }
}
