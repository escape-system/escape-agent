//! `IntoResponse` adapter for [`escape_types::ApiError`].
//!
//! The orphan rule prevents implementing `axum::response::IntoResponse` for a
//! type defined in `escape-types`, so the server wraps it here.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use escape_types::ApiError;

/// Newtype carrying an API error into an HTTP response.
#[derive(Debug)]
pub struct ErrorResponse(pub ApiError);

impl From<ApiError> for ErrorResponse {
    fn from(error: ApiError) -> Self {
        Self(error)
    }
}

impl From<escape_store::StoreError> for ErrorResponse {
    fn from(error: escape_store::StoreError) -> Self {
        use escape_store::StoreError;
        let mapped = match &error {
            StoreError::Conflict(message) => ApiError::conflict(message.clone()),
            StoreError::NotFound(message) => ApiError::not_found("NotFoundError", message.clone()),
            StoreError::InvalidCursor(message) | StoreError::Invalid(message) => {
                ApiError::new(400, "BadRequestError", message.clone())
            }
            StoreError::Sqlite(_)
            | StoreError::Io(_)
            | StoreError::Json(_)
            | StoreError::Corrupt(_)
            | StoreError::Closed
            | StoreError::Task(_)
            | StoreError::MigrationChecksum(_) => {
                tracing::error!(error = %error, "store operation failed");
                ApiError::internal("Internal error")
            }
        };
        Self(mapped)
    }
}

impl IntoResponse for ErrorResponse {
    fn into_response(self) -> Response {
        let status =
            StatusCode::from_u16(self.0.status()).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
        (status, Json(self.0.body())).into_response()
    }
}

/// Convenience extension so handlers can write `error.respond()`.
pub trait Respond {
    fn respond(self) -> Response;
}

impl Respond for ApiError {
    fn respond(self) -> Response {
        ErrorResponse(self).into_response()
    }
}
