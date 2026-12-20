//! Typed errors returned by [`super::AutomationService`].

use escape_store::StoreError;

/// Errors mapped to HTTP status codes by `escape-server`.
#[derive(Debug, thiserror::Error)]
pub enum AutomationError {
    /// Malformed request or unsupported trigger/action (HTTP 400 `InvalidRequestError`).
    #[error("{0}")]
    InvalidRequest(String),
    /// Automation does not exist or is outside the requested project scope (HTTP 404 `AutomationNotFoundError`).
    #[error("automation not found: {0}")]
    NotFound(String),
    /// Referenced creator or target session does not exist (HTTP 404 `SessionNotFoundError`).
    #[error("session not found: {0}")]
    SessionNotFound(String),
    /// Permission denial or cross-project target rejection (HTTP 403 `ForbiddenError`).
    #[error("{0}")]
    Forbidden(String),
    /// Automations are disabled in configuration (HTTP 403 `ForbiddenError`).
    #[error("automations are disabled")]
    Disabled,
    /// Underlying SQLite store failure (HTTP 500).
    #[error(transparent)]
    Store(#[from] StoreError),
    /// Unexpected internal runtime failure (HTTP 500).
    #[error("{0}")]
    Internal(String),
}

impl AutomationError {
    /// Canonical wire error name matching `escape-server` status mapping.
    #[must_use]
    pub const fn error_name(&self) -> &'static str {
        match self {
            Self::InvalidRequest(_) => "InvalidRequestError",
            Self::NotFound(_) => "AutomationNotFoundError",
            Self::SessionNotFound(_) => "SessionNotFoundError",
            Self::Forbidden(_) | Self::Disabled => "ForbiddenError",
            Self::Store(_) | Self::Internal(_) => "InternalError",
        }
    }
}
