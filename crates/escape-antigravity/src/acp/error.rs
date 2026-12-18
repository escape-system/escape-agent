//! Typed errors for the ACP client.
//!
//! Every failure path is represented here; malformed agent output becomes
//! [`AcpError::Protocol`] rather than a panic.

use std::time::Duration;

use super::discovery::RuntimeVersion;

/// Result alias used by the ACP client.
pub type Result<T> = std::result::Result<T, AcpError>;

/// Errors surfaced by the ACP client, discovery and process management.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    /// No official Antigravity runtime was found.
    #[error("Antigravity ACP runtime not found: {0}")]
    RuntimeNotFound(String),
    /// The runtime is older than the supported minimum.
    #[error(
        "Antigravity ACP runtime {found} is older than the minimum {minimum}; run `agy update`"
    )]
    RuntimeTooOld {
        /// Version reported by the runtime.
        found: RuntimeVersion,
        /// Minimum accepted version.
        minimum: RuntimeVersion,
    },
    /// The runtime could not be probed for a version.
    #[error("failed to probe Antigravity runtime {program}: {message}")]
    VersionProbe {
        /// Runtime path or name.
        program: String,
        /// Why the probe failed.
        message: String,
    },
    /// The child process could not be started.
    #[error("failed to start ACP runtime {program}: {message}")]
    Spawn {
        /// Runtime path or name.
        program: String,
        /// Underlying spawn failure.
        message: String,
    },
    /// The transport failed.
    #[error("ACP transport error: {0}")]
    Transport(String),
    /// The connection is closed.
    #[error("ACP connection closed")]
    Closed,
    /// The agent process exited.
    #[error("ACP agent exited: {0}")]
    Exited(String),
    /// A request timed out.
    #[error("ACP request timed out after {0:?}")]
    Timeout(Duration),
    /// The agent sent something that is not valid ACP.
    #[error("ACP protocol error: {0}")]
    Protocol(String),
    /// The agent answered with a JSON-RPC error.
    #[error("ACP agent error {code}: {message}")]
    Agent {
        /// JSON-RPC error code.
        code: i64,
        /// JSON-RPC error message.
        message: String,
        /// Optional JSON-RPC error data.
        data: Option<serde_json::Value>,
    },
    /// The agent requires authentication before serving the request.
    #[error("ACP agent requires authentication: {message}")]
    AuthRequired {
        /// Message sent by the agent.
        message: String,
    },
    /// The request was cancelled.
    #[error("ACP request was cancelled")]
    Cancelled,
    /// The agent did not advertise the required capability.
    #[error("ACP agent does not support {0}")]
    Unsupported(&'static str),
    /// The caller invoked an unknown or unsupported JSON-RPC client method.
    #[error("unsupported ACP client method: {0}")]
    MethodNotFound(String),
    /// The agent speaks an incompatible protocol version.
    #[error("ACP agent speaks protocol version {agent}, but this client supports {client}")]
    UnsupportedVersion {
        /// Version returned by the agent.
        agent: u32,
        /// Version supported by this client.
        client: u32,
    },
    /// A parameter was malformed.
    #[error("invalid ACP parameters: {0}")]
    InvalidParams(String),
    /// I/O failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// JSON failed.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

impl AcpError {
    /// Builds the typed error for a JSON-RPC error object.
    pub fn from_rpc(code: i64, message: String, data: Option<serde_json::Value>) -> Self {
        match code {
            super::protocol::codes::AUTH_REQUIRED => Self::AuthRequired { message },
            super::protocol::codes::CANCELLED => Self::Cancelled,
            _ => Self::Agent {
                code,
                message,
                data,
            },
        }
    }

    /// Whether the failure means the agent needs authentication.
    #[must_use]
    pub fn is_auth_required(&self) -> bool {
        matches!(self, Self::AuthRequired { .. })
    }
}
