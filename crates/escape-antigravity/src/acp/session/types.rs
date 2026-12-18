//! Client configuration options, update event wrapper, and OAuth stdout markers.

use std::time::Duration;

use tokio::sync::mpsc;

use super::super::protocol::SessionUpdate;

/// Stdout/stderr prefix `agy` prints when waiting for browser sign-in.
pub const AUTH_STDOUT_PREFIX: &str = "Open the following link to authenticate the ACP server: ";
/// Marker prefix used by the browser suppression helper on stderr.
pub const AUTH_BROWSER_MARKER: &str = "__ESCAPE_ANTIGRAVITY_AUTH_URL__";

/// Default timeout for one JSON-RPC request.
pub const DEFAULT_REQUEST_TIMEOUT: Duration = Duration::from_secs(120);

/// Client configuration passed to `initialize` and stream monitoring.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct AcpClientOptions {
    /// Advertise `fs.readTextFile` support.
    pub read_text_file: bool,
    /// Advertise `fs.writeTextFile` support. Keep `false` for Antigravity so
    /// the runtime emits structured diff edits instead of whole-file overwrites.
    pub write_text_file: bool,
    /// Advertise `terminal` capability.
    pub terminal: bool,
    /// Advertise `auth.terminal` capability.
    pub auth_terminal: bool,
    /// Optional channel receiving intercepted OAuth URLs from stdout/stderr.
    pub auth_url_tx: Option<mpsc::UnboundedSender<String>>,
}

impl Default for AcpClientOptions {
    fn default() -> Self {
        Self {
            read_text_file: true,
            write_text_file: false,
            terminal: false,
            auth_terminal: true,
            auth_url_tx: None,
        }
    }
}

/// A decoded `session/update`.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionUpdateEvent {
    /// Session the update belongs to.
    pub session_id: String,
    /// The update.
    pub update: SessionUpdate,
}
