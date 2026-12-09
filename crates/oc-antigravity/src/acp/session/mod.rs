//! JSON-RPC 2.0 connection over a stdio child plus typed ACP client methods.
//!
//! One reader task decodes newline-delimited frames: responses resolve pending
//! requests, notifications reach the event subscriber, and agent-initiated
//! requests are dispatched to the [`AcpClientHandler`]. Every pending request is
//! failed exactly once when the connection closes, so callers never hang on a
//! dead agent.

mod connection;

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{broadcast, mpsc};

use super::client::AcpClientHandler;
use super::error::{AcpError, Result};
use super::process::RuntimeProcess;
use super::protocol::{
    AuthenticateParams, CancelParams, ContentBlock, InitializeParams, InitializeResponse,
    PromptParams, PromptResponse, SessionIdParams, SessionListParams, SessionListResponse,
    SessionNewResponse, SessionSetModeParams, SessionSetupParams, SessionUpdate,
};

pub use connection::AcpConnection;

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

/// A high-level ACP client bound to one Antigravity runtime process.
///
/// The client owns the child process: dropping it kills the process tree on
/// Unix process-group semantics (or `taskkill /T` on Windows), so an abandoned
/// client never leaves orphan helpers behind.
#[derive(Debug)]
pub struct AcpClient {
    connection: AcpConnection,
    initialize: InitializeResponse,
    process: Option<RuntimeProcess>,
}

impl AcpClient {
    /// Connects to an already spawned runtime with default client options.
    pub async fn connect(
        process: RuntimeProcess,
        handler: Arc<dyn AcpClientHandler>,
        timeout: Duration,
    ) -> Result<Self> {
        Self::connect_with_options(process, handler, timeout, AcpClientOptions::default()).await
    }

    /// Connects to an already spawned runtime with explicit capability/stream options.
    pub async fn connect_with_options(
        mut process: RuntimeProcess,
        handler: Arc<dyn AcpClientHandler>,
        timeout: Duration,
        options: AcpClientOptions,
    ) -> Result<Self> {
        let connection =
            AcpConnection::start_with_auth_urls(&mut process, handler, options.auth_url_tx)?;
        let params = InitializeParams {
            protocol_version: super::protocol::PROTOCOL_VERSION,
            client_capabilities: super::protocol::ClientCapabilities {
                fs: Some(super::protocol::FsCapabilities {
                    read_text_file: options.read_text_file,
                    write_text_file: options.write_text_file,
                }),
                terminal: Some(options.terminal),
                auth: Some(super::protocol::ClientAuthCapabilities {
                    terminal: options.auth_terminal,
                }),
            },
            client_info: Some(super::protocol::Implementation {
                name: super::protocol::CLIENT_NAME.to_owned(),
                title: Some(super::protocol::CLIENT_TITLE.to_owned()),
                version: super::protocol::CLIENT_VERSION.to_owned(),
            }),
        };
        let result = connection
            .request("initialize", Some(serde_json::to_value(params)?), timeout)
            .await?;
        let initialize: InitializeResponse = serde_json::from_value(result)?;
        if initialize.protocol_version != super::protocol::PROTOCOL_VERSION {
            return Err(AcpError::UnsupportedVersion {
                agent: initialize.protocol_version,
                client: super::protocol::PROTOCOL_VERSION,
            });
        }
        Ok(Self {
            connection,
            initialize,
            process: Some(process),
        })
    }

    /// Raw `initialize` response negotiated with the agent.
    #[must_use]
    pub fn initialize_response(&self) -> &InitializeResponse {
        &self.initialize
    }

    /// Negotiated agent capabilities.
    #[must_use]
    pub fn capabilities(&self) -> &super::protocol::AgentCapabilities {
        &self.initialize.agent_capabilities
    }

    /// Advertised authentication methods.
    #[must_use]
    pub fn auth_methods(&self) -> &[super::protocol::AuthMethod] {
        &self.initialize.auth_methods
    }

    /// Subscribes to session updates.
    #[must_use]
    pub fn subscribe(&self) -> broadcast::Receiver<SessionUpdateEvent> {
        self.connection.subscribe()
    }

    /// Authenticates with an advertised agent-flow method.
    pub async fn authenticate(&self, method_id: &str, timeout: Duration) -> Result<()> {
        let params = AuthenticateParams {
            method_id: method_id.to_owned(),
        };
        self.connection
            .request("authenticate", Some(serde_json::to_value(params)?), timeout)
            .await
            .map(|_| ())
    }

    /// Ends the authenticated state (requires the `auth.logout` capability).
    pub async fn logout(&self, timeout: Duration) -> Result<()> {
        if !self.capabilities().can_logout() {
            return Err(AcpError::Unsupported("logout"));
        }
        self.connection
            .request("logout", Some(json!({})), timeout)
            .await
            .map(|_| ())
    }

    /// Creates a session rooted at the absolute `cwd`.
    pub async fn new_session(
        &self,
        cwd: &std::path::Path,
        mcp_servers: Vec<Value>,
        timeout: Duration,
    ) -> Result<SessionNewResponse> {
        self.new_session_with_meta(cwd, mcp_servers, None, timeout)
            .await
    }

    /// Creates a session rooted at the absolute `cwd` with optional `_meta`.
    pub async fn new_session_with_meta(
        &self,
        cwd: &std::path::Path,
        mcp_servers: Vec<Value>,
        meta: Option<Value>,
        timeout: Duration,
    ) -> Result<SessionNewResponse> {
        let cwd = absolute(cwd)?;
        let params = SessionSetupParams {
            cwd: cwd.display().to_string(),
            mcp_servers,
            meta,
        };
        let result = self
            .connection
            .request("session/new", Some(serde_json::to_value(params)?), timeout)
            .await?;
        Ok(serde_json::from_value(result)?)
    }

    /// Loads a session and replays its history as `session/update` events.
    pub async fn load_session(
        &self,
        session_id: &str,
        cwd: &std::path::Path,
        mcp_servers: Vec<Value>,
        timeout: Duration,
    ) -> Result<()> {
        self.load_session_with_meta(session_id, cwd, mcp_servers, None, timeout)
            .await
            .map(|_| ())
    }

    /// Loads a session with optional `_meta` and returns the setup payload.
    pub async fn load_session_with_meta(
        &self,
        session_id: &str,
        cwd: &std::path::Path,
        mcp_servers: Vec<Value>,
        meta: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if !self.capabilities().can_load_session() {
            return Err(AcpError::Unsupported("session/load"));
        }
        let params = SessionIdParams {
            session_id: session_id.to_owned(),
            cwd: absolute(cwd)?.display().to_string(),
            mcp_servers,
            meta,
        };
        self.connection
            .request("session/load", Some(serde_json::to_value(params)?), timeout)
            .await
    }

    /// Reconnects to a session without replaying history.
    pub async fn resume_session(
        &self,
        session_id: &str,
        cwd: &std::path::Path,
        mcp_servers: Vec<Value>,
        timeout: Duration,
    ) -> Result<()> {
        self.resume_session_with_meta(session_id, cwd, mcp_servers, None, timeout)
            .await
            .map(|_| ())
    }

    /// Reconnects to a session with optional `_meta` and returns the setup payload.
    pub async fn resume_session_with_meta(
        &self,
        session_id: &str,
        cwd: &std::path::Path,
        mcp_servers: Vec<Value>,
        meta: Option<Value>,
        timeout: Duration,
    ) -> Result<Value> {
        if !self.capabilities().can_resume() {
            return Err(AcpError::Unsupported("session/resume"));
        }
        let params = SessionIdParams {
            session_id: session_id.to_owned(),
            cwd: absolute(cwd)?.display().to_string(),
            mcp_servers,
            meta,
        };
        self.connection
            .request(
                "session/resume",
                Some(serde_json::to_value(params)?),
                timeout,
            )
            .await
    }

    /// Lists sessions known to the agent when `session/list` is supported.
    pub async fn list_sessions(
        &self,
        cwd: Option<&std::path::Path>,
        cursor: Option<&str>,
        timeout: Duration,
    ) -> Result<SessionListResponse> {
        if !self.capabilities().can_list_sessions() {
            return Err(AcpError::Unsupported("session/list"));
        }
        let params = SessionListParams {
            cwd: cwd.map(|p| p.display().to_string()),
            cursor: cursor.map(ToOwned::to_owned),
        };
        let result = self
            .connection
            .request("session/list", Some(serde_json::to_value(params)?), timeout)
            .await?;
        Ok(serde_json::from_value(result)?)
    }

    /// Sets the active session permission/interaction mode.
    pub async fn set_mode(
        &self,
        session_id: &str,
        mode_id: &str,
        timeout: Duration,
    ) -> Result<Value> {
        let params = SessionSetModeParams {
            session_id: session_id.to_owned(),
            mode_id: mode_id.to_owned(),
        };
        self.connection
            .request(
                "session/set_mode",
                Some(serde_json::to_value(params)?),
                timeout,
            )
            .await
    }

    /// Sends a prompt and waits for the turn to end.
    ///
    /// Progress arrives on [`Self::subscribe`]; the returned response carries
    /// the open `stopReason` string.
    pub async fn prompt(
        &self,
        session_id: &str,
        prompt: Vec<ContentBlock>,
        timeout: Duration,
    ) -> Result<PromptResponse> {
        let params = PromptParams {
            session_id: session_id.to_owned(),
            prompt,
        };
        let result = self
            .connection
            .request(
                "session/prompt",
                Some(serde_json::to_value(params)?),
                timeout,
            )
            .await?;
        Ok(serde_json::from_value(result)?)
    }

    /// Asks the agent to stop the current turn (a notification, no response).
    pub async fn cancel(&self, session_id: &str) -> Result<()> {
        let params = CancelParams {
            session_id: session_id.to_owned(),
        };
        self.connection
            .notify("session/cancel", Some(serde_json::to_value(params)?))
            .await
    }

    /// Closes an active session when the agent advertises support.
    pub async fn close_session(&self, session_id: &str, timeout: Duration) -> Result<()> {
        if self.capabilities().session_capabilities.close.is_none() {
            return Err(AcpError::Unsupported("session/close"));
        }
        self.connection
            .request(
                "session/close",
                Some(json!({ "sessionId": session_id })),
                timeout,
            )
            .await
            .map(|_| ())
    }

    /// Sets a session configuration option (model, thinking level, mode).
    pub async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
        timeout: Duration,
    ) -> Result<Value> {
        self.connection
            .request(
                "session/set_config_option",
                Some(json!({
                    "sessionId": session_id,
                    "configId": config_id,
                    "value": value,
                })),
                timeout,
            )
            .await
    }

    /// Sets the active model directly via `session/set_model` when supported.
    pub async fn set_model(
        &self,
        session_id: &str,
        model_id: &str,
        timeout: Duration,
    ) -> Result<Value> {
        self.connection
            .request(
                "session/set_model",
                Some(json!({
                    "sessionId": session_id,
                    "modelId": model_id,
                })),
                timeout,
            )
            .await
    }

    /// The raw connection for methods not wrapped above.
    #[must_use]
    pub fn connection(&self) -> &AcpConnection {
        &self.connection
    }

    /// Whether the underlying JSON-RPC connection has closed.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.connection.is_closed()
    }

    /// Closes the connection; the runtime process should then be shut down.
    pub async fn close(&self) {
        self.connection.close().await;
    }

    /// Gracefully stops the runtime after closing the connection.
    pub async fn shutdown(mut self) {
        self.connection.close().await;
        if let Some(process) = self.process.take() {
            process.shutdown().await;
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        // `kill_on_drop` on the child plus the process group from spawn make
        // the OS clean up the tree when the handle is released.
        self.process.take();
    }
}

fn absolute(cwd: &std::path::Path) -> Result<std::path::PathBuf> {
    if cwd.is_absolute() {
        return Ok(cwd.to_path_buf());
    }
    Err(AcpError::InvalidParams(format!(
        "ACP cwd must be an absolute path: {}",
        cwd.display()
    )))
}
