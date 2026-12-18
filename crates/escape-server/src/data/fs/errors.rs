//! Protocol error constructors shared inside the filesystem module.

use escape_types::{ApiError, LocationRef};

pub(crate) fn file_not_found(path: &str) -> ApiError {
    ApiError::not_found("FileNotFoundError", format!("File not found: {path}"))
        .with("path", serde_json::json!(path))
}

pub(crate) fn location_not_found(location: &LocationRef) -> ApiError {
    ApiError::not_found(
        "LocationNotFoundError",
        format!("Location not found: {}", location.directory),
    )
    .with(
        "location",
        serde_json::json!({"directory": location.directory, "project": location.project}),
    )
}

pub(crate) fn internal(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(error = %error, "filesystem operation failed");
    ApiError::internal("Internal error")
}
