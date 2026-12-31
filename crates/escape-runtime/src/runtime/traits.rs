use std::sync::Arc;

use escape_config::ConfigService;
use escape_llm::{CatalogCell, LlmError, LlmRequest, LlmStream, SharedLlmClient};
use escape_store::Store;
use escape_tools::ToolRegistry;
use escape_types::{EventEnvelope, SessionInfo, StructuredError};
use futures_util::future::BoxFuture;

/// Sink that publishes protocol events. The server implements this over its SSE
/// bus; the runtime never depends on `escape-server`.
pub trait EventSink: Send + Sync {
    /// Publish one envelope. Must not block; the runtime calls it from the
    /// session actor.
    fn publish(&self, event: EventEnvelope);
}

/// A permission question raised while a tool is being authorised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionAsk {
    pub session_id: String,
    pub message_id: String,
    pub tool_call_id: String,
    pub tool: String,
    pub action: String,
    pub resources: Vec<String>,
    /// Human-readable prompt for the client; optional.
    pub message: Option<String>,
}

/// Result of asking the host to resolve a permission request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PermissionDecision {
    Allow,
    Deny { message: String },
}

/// Host-provided permission resolver. `Ask` rules are handed to this handler;
/// `Allow`/`Deny` config rules never reach it.
pub trait PermissionHandler: Send + Sync {
    fn resolve(&self, request: PermissionAsk) -> BoxFuture<'static, PermissionDecision>;

    /// Whether `session_id` currently has an unanswered permission prompt
    /// waiting on a human reply. Used by `wait_child` so human wait time is
    /// never charged as child inactivity.
    fn is_waiting_permission(&self, _session_id: &str) -> bool {
        false
    }
}

/// Provider call surface used by the turn loop. The production implementation
/// is [`LlmClientAdapter`]; tests supply scripted implementations so no HTTP
/// request is ever made.
pub trait ModelClient: Send + Sync {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>>;
}

/// [`ModelClient`] over the real [`SharedLlmClient`].
#[derive(Debug, Clone)]
pub struct LlmClientAdapter {
    client: Arc<SharedLlmClient>,
}

impl LlmClientAdapter {
    #[must_use]
    pub fn new(client: Arc<SharedLlmClient>) -> Self {
        Self { client }
    }
}

impl ModelClient for LlmClientAdapter {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        let client = Arc::clone(&self.client);
        Box::pin(async move { client.0.stream(request).await })
    }
}

/// Host-supplied tool source. The runtime calls every provider once per
/// execution and merges the returned tools after the static registry, so a
/// provider may replace a built-in by name.
///
/// `session` is the resolved session row and `agent` the agent id that owns
/// the turn. Providers must be cheap and synchronous: the turn loop holds no
/// async lock across the call.
pub trait ToolProvider: Send + Sync {
    /// Tools visible to this session/agent combination.
    fn tools(&self, session: &SessionInfo, agent: &str) -> Vec<Arc<dyn escape_tools::Tool>>;
}

/// Host-supplied post-edit diagnostics (typically LSP errors/warnings) so
/// `escape-runtime` stays decoupled from `escape-lsp`.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PostEditDiagnostics {
    /// Preformatted diagnostic block (for example `<lsp_diagnostics>...</lsp_diagnostics>`),
    /// omitted when there are no actionable diagnostics.
    pub formatted: Option<String>,
    /// Total diagnostic count surfaced for the edited files.
    pub error_count: usize,
    /// Optional structured diagnostic payload stored on `metadata.diagnostics`.
    pub metadata: Option<serde_json::Value>,
}

/// Maximum number of consecutive times a [`PluginHookSink::on_idle`] stop hook
/// may block clean turn settlement before the runtime settles unconditionally.
pub const MAX_STOP_HOOK_BLOCKS: u32 = 8;

/// Payload passed to [`PluginHookSink::before_tool_execute`] and
/// [`PluginHookSink::after_tool_execute`].
#[derive(Debug, Clone, PartialEq)]
pub struct ToolHookEvent {
    pub session_id: String,
    pub tool_call_id: String,
    pub tool_name: String,
    pub working_dir: String,
    pub input: serde_json::Value,
}

/// Outcome passed to [`PluginHookSink::after_tool_execute`] for both success
/// and failure paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolHookOutcome {
    pub ok: bool,
    pub output: Option<String>,
    pub error: Option<String>,
    pub duration_ms: u64,
}

/// Decision returned by [`PluginHookSink::before_tool_execute`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ToolHookDecision {
    Allow,
    Block { reason: String },
}

/// Decision returned by [`PluginHookSink::on_idle`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopHookDecision {
    Allow,
    Continue { reason: String },
}

/// Thin host hook surface for plugin `PreToolUse`, `PostToolUse`, and `Stop`
/// lifecycle callbacks without coupling `escape-runtime` to `escape-plugin`.
pub trait PluginHookSink: Send + Sync {
    /// Invoked after authorization succeeds and before a tool executes.
    fn before_tool_execute(&self, _event: ToolHookEvent) -> BoxFuture<'static, ToolHookDecision> {
        Box::pin(async { ToolHookDecision::Allow })
    }

    /// Invoked after tool execution completes on both success and error paths.
    fn after_tool_execute(
        &self,
        _event: ToolHookEvent,
        _outcome: ToolHookOutcome,
    ) -> BoxFuture<'static, ()> {
        Box::pin(async {})
    }

    /// Invoked before settling a turn cleanly as `Succeeded`.
    fn on_idle(
        &self,
        _session_id: String,
        _working_dir: String,
        _stop_hook_blocks: u32,
    ) -> BoxFuture<'static, StopHookDecision> {
        Box::pin(async { StopHookDecision::Allow })
    }
}

/// Optional host hook invoked after non-preview code mutations.
#[async_trait::async_trait]
pub trait EditDiagnosticsHook: Send + Sync {
    async fn after_edit(&self, root: &std::path::Path, files: &[String]) -> PostEditDiagnostics;
}

/// Lifecycle state of a tool invocation executed inside an external agent harness.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HarnessToolStatus {
    Pending,
    InProgress,
    Completed,
    Failed,
}

/// Binary attachment forwarded from the user's chat prompt to an external harness.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarnessAttachment {
    pub data: String,
    pub mime_type: String,
    pub filename: Option<String>,
}

/// Streaming events emitted by a [`HarnessTurnHook`] while driving a turn.
#[derive(Debug, Clone)]
pub enum HarnessStreamEvent {
    TextDelta(String),
    TextEnd(String),
    ReasoningDelta(String),
    ReasoningEnd,
    ToolCallStart {
        id: String,
        name: String,
        input: serde_json::Value,
        /// Provider/harness-owned replay marker (`source: "acp" | "mcp_bridge"`, ...).
        native: Option<serde_json::Value>,
    },
    ToolCallUpdate {
        id: String,
        status: HarnessToolStatus,
        name: Option<String>,
        input: Option<serde_json::Value>,
        output: Option<String>,
        error: Option<String>,
        metadata: Option<serde_json::Value>,
        /// Provider/harness-owned replay marker (`source: "acp" | "mcp_bridge"`, ...).
        native: Option<serde_json::Value>,
    },
    /// Cumulative turn usage totals reported by the harness.
    ///
    /// The runtime tracks per-turn high-water marks (clamping negative or
    /// non-finite values to `0` and ignoring downward rebounds), adds only
    /// positive deltas to the session store, and emits `SessionUsageUpdated`
    /// with those same deltas when any delta is positive.
    Usage {
        input: i64,
        output: i64,
        reasoning: i64,
        cache_read: i64,
        cost: f64,
    },
    /// Harness paused waiting on an interactive user question reply.
    QuestionRequested {
        request_id: String,
    },
    /// Previously requested interactive user question was resolved or cancelled.
    QuestionResolved {
        request_id: String,
    },
}

/// Context passed to [`HarnessTurnHook::policy_prompt_notes`] when assembling
/// harness-specific system prompt addenda.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)]
pub struct HarnessPolicyNoteContext<'a> {
    pub agent_id: &'a str,
    pub model: &'a escape_types::ModelRef,
    pub directory: &'a str,
    pub flags: escape_config::SessionFlags,
    pub root_restricted: bool,
    pub root_tools_mode: escape_config::RootToolsMode,
    pub is_coordinator: bool,
    pub can_spawn: bool,
    pub foreman_enabled: bool,
}

/// Inputs passed to a [`HarnessTurnHook`] when a session model delegates full turns
/// to an official external agent runtime (such as Antigravity `agy acp`).
#[derive(Clone)]
pub struct HarnessTurnRequest {
    pub session_id: String,
    pub assistant_message_id: String,
    pub directory: String,
    pub agent_id: String,
    pub model: escape_types::ModelRef,
    pub resolved_model: escape_llm::ResolvedModel,
    pub prompt_text: String,
    pub attachments: Vec<HarnessAttachment>,
    pub transcript_summary: Option<String>,
    pub system_append: Option<String>,
    pub acp_session_id: Option<String>,
    pub permissions: Arc<dyn PermissionHandler>,
    pub permission_auto_allow: bool,
    pub orchestration_auto_allow: bool,
    pub flags: escape_config::SessionFlags,
    pub restricts_root_tools: bool,
    pub root_tools_mode: escape_config::RootToolsMode,
    pub policy_signature: String,
}

impl std::fmt::Debug for HarnessTurnRequest {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("HarnessTurnRequest")
            .field("session_id", &self.session_id)
            .field("agent_id", &self.agent_id)
            .field("model", &self.model)
            .field("acp_session_id", &self.acp_session_id)
            .field("permission_auto_allow", &self.permission_auto_allow)
            .finish_non_exhaustive()
    }
}

/// Final outcome returned when [`HarnessTurnHook::run_turn`] finishes or cancels.
#[derive(Debug, Clone)]
pub struct HarnessTurnOutcome {
    pub acp_session_id: Option<String>,
    pub interrupted: bool,
    pub finish: escape_types::message::FinishReason,
    pub raw_finish: Option<String>,
    pub error: Option<StructuredError>,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub reasoning_tokens: i64,
    pub cache_read_tokens: i64,
    pub cost: f64,
}

pub use tokio_util::sync::CancellationToken as HarnessCancelToken;

/// Optional host hook delegating full agentic turns for external harness
/// providers (ToS-safe ACP mode) without running the built-in HTTP step loop.
#[async_trait::async_trait]
pub trait HarnessTurnHook: Send + Sync {
    /// Returns `true` when `model` should delegate turns through this hook.
    fn handles(&self, model: &escape_types::ModelRef) -> bool;

    /// Resolves a model reference dynamically when absent from the static catalog.
    fn resolve_model(
        &self,
        _catalog: &escape_llm::Catalog,
        _reference: &str,
    ) -> Option<escape_llm::ResolvedModel> {
        None
    }

    /// Snapshot isolated harness credential/profile pool health (such as `antigravity-acp` profiles).
    fn pool_health(&self, _now_ms: i64) -> Vec<escape_tools::key_health::KeyHealthProvider> {
        Vec::new()
    }

    /// Returns built-in and dynamically discovered models served by this harness.
    fn dynamic_models(&self) -> Vec<escape_llm::ModelInfo> {
        Vec::new()
    }

    /// Human-readable label for this external harness runtime (used in generic
    /// prompt headings and diagnostics instead of hardcoding one vendor).
    #[allow(clippy::unnecessary_literal_bound)]
    fn runtime_label(&self) -> &str {
        "external harness"
    }

    /// Optional harness-specific policy addendum appended to the system prompt.
    fn policy_prompt_notes(&self, _context: &HarnessPolicyNoteContext<'_>) -> Option<String> {
        None
    }

    /// Executes one full conversational turn and streams normalized updates.
    async fn run_turn(
        &self,
        request: HarnessTurnRequest,
        cancel: HarnessCancelToken,
        events: tokio::sync::mpsc::UnboundedSender<HarnessStreamEvent>,
    ) -> HarnessTurnOutcome;
}

/// Boxed future returned by [`ScribeModel`].
pub type ScribeFuture<'a, T> = std::pin::Pin<Box<dyn std::future::Future<Output = T> + Send + 'a>>;

/// Failure returned by a host-supplied [`ScribeModel`].
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ScribeError {
    #[error("scribe model failed: {0}")]
    Model(String),
}

/// Host-supplied one-shot text completion used by the `digest` tool.
pub trait ScribeModel: Send + Sync {
    fn complete<'a>(&'a self, prompt: &'a str) -> ScribeFuture<'a, Result<String, ScribeError>>;
}

/// Construction inputs for [`crate::Runtime`].
#[derive(Clone)]
pub struct RuntimeConfig {
    pub store: Arc<Store>,
    pub config: Arc<ConfigService>,
    /// Swappable catalog. A live refresh replaces it without a restart, so
    /// the picker and the turn loop can never disagree about a model.
    pub catalog: Arc<CatalogCell>,
    pub client: Arc<SharedLlmClient>,
    pub tools: Arc<ToolRegistry>,
    pub sink: Arc<dyn EventSink>,
    pub permissions: Arc<dyn PermissionHandler>,
}

impl std::fmt::Debug for RuntimeConfig {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("RuntimeConfig")
            .field("store", &self.store)
            .field("tools", &self.tools)
            .finish_non_exhaustive()
    }
}

/// Failures the runtime reports to its host. Turn-level model failures are not
/// returned from [`crate::Runtime::notify`]; they are persisted and published as
/// `session.execution.failed` so the actor can continue with the next prompt.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeError {
    #[error(transparent)]
    Store(#[from] escape_store::StoreError),
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("configuration error: {0}")]
    Config(String),
    #[error("session not found: {0}")]
    SessionNotFound(String),
    #[error("agent not found: {0}")]
    AgentNotFound(String),
    #[error("model unavailable: {0}")]
    ModelUnavailable(String),
    #[error("invalid session: {0}")]
    InvalidSession(String),
    #[error("execution cancelled")]
    Cancelled,
    #[error("runtime is shut down")]
    Shutdown,
    #[error("timed out waiting for session {0} to become idle")]
    Timeout(String),
    #[error("task failed: {0}")]
    Task(String),
}

impl RuntimeError {
    /// Wire error used by assistant messages and terminal execution events.
    #[must_use]
    pub fn structured(&self) -> StructuredError {
        let mut status: Option<u16> = None;
        let mut retry_after_ms: Option<i64> = None;
        let kind = match self {
            Self::Store(_) | Self::Task(_) => "InternalError",
            Self::Llm(err) => {
                use escape_llm::LlmError;
                match err {
                    LlmError::Http {
                        status: code,
                        retry_after_ms: retry_ms,
                        ..
                    } => {
                        status = Some(*code);
                        retry_after_ms = retry_ms.and_then(|ms| i64::try_from(ms).ok());
                        "ProviderError"
                    }
                    LlmError::Failure { message, .. } => {
                        status = parse_embedded_http_status(message);
                        "ProviderError"
                    }
                    LlmError::AllCooling {
                        retry_after_ms: wait_ms,
                        ..
                    } => {
                        retry_after_ms = Some(i64::try_from(*wait_ms).unwrap_or(i64::MAX));
                        "CooldownError"
                    }
                    LlmError::UnknownProvider { .. }
                    | LlmError::UnknownModel { .. }
                    | LlmError::UnknownVariant { .. } => "ModelNotFoundError",
                    _ => "ProviderError",
                }
            }
            Self::Config(_) => "ConfigError",
            Self::SessionNotFound(_) | Self::InvalidSession(_) => "NotFoundError",
            Self::AgentNotFound(_) => "AgentNotFoundError",
            Self::ModelUnavailable(_) => "ModelNotFoundError",
            Self::Cancelled | Self::Shutdown => "MessageAbortedError",
            Self::Timeout(_) => "TimeoutError",
        };
        let mut out = StructuredError::new(kind, self.to_string());
        out.status = status;
        out.retry_after_ms = retry_after_ms;
        out
    }
}

fn parse_embedded_http_status(message: &str) -> Option<u16> {
    let rest = message.strip_prefix("HTTP ")?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    if digits.len() == 3 {
        digits.parse::<u16>().ok()
    } else {
        None
    }
}
