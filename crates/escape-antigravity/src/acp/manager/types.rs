//! Public types for the ToS-safe Antigravity ACP control-plane manager.

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::super::discovery::RuntimeSource;
use super::super::install::{ANTIGRAVITY_CLI_MANIFEST_BASE, InstallState, MIN_INSTALL_FREE_BYTES};
use super::super::normalize::NormalizedQuestion;
use super::super::outcome::TurnOutcomeClassification;
use super::super::profile::{AntigravityAuthMethod, LoginRedirectKind};
use super::super::usage::AntigravityUsageReport;

/// Bridge endpoint metadata connecting spawned `escape-agent mcp` stdio processes
/// back to the running `escape-agent` server's runtime orchestration tools.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct AcpMcpBridgeTarget {
    /// Private (`0o600`) bridge descriptor file containing `{ "url", "token" }`.
    pub bridge_file: Option<PathBuf>,
    /// Fallback loopback server URL when no bridge file is used (e.g. tests).
    pub server_url: Option<String>,
    /// Optional bearer token for the MCP bridge endpoints.
    pub bearer_token: Option<String>,
}

impl std::fmt::Debug for AcpMcpBridgeTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AcpMcpBridgeTarget")
            .field("bridge_file", &self.bridge_file)
            .field("server_url", &self.server_url)
            .field(
                "bearer_token",
                &self.bearer_token.as_ref().map(|_| "[REDACTED]"),
            )
            .finish()
    }
}

/// Per-session runtime policy metadata bound to an ACP session.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AcpSessionPolicy {
    /// Escape Agent session identifier (`ses_...`) owning this ACP session.
    pub escape_session_id: Option<String>,
    /// Disable direct filesystem/shell tools (native & MCP), exposing orchestration tools only.
    pub restrict_direct_tools: bool,
    /// Expose read-only inspection tools (`read`, `glob`, `grep`, `code_map`) while hiding write/shell tools.
    pub read_only_direct_tools: bool,
    /// Stable policy fingerprint so flag/agent changes cleanly refresh the ACP session.
    pub policy_key: Option<String>,
}

/// Configuration for constructing an [`super::AntigravityAcpManager`].
#[derive(Debug, Clone)]
pub struct AntigravityAcpConfig {
    /// Root state directory containing isolated provider profiles and caches.
    pub state_dir: PathBuf,
    /// Directory storing optional user-triggered managed `agy` CLI installs.
    pub managed_dir: PathBuf,
    /// Explicit user override path to `agy`/`antigravity`.
    pub configured_binary: Option<PathBuf>,
    /// Manifest updater channel URL.
    pub manifest_base_url: String,
    /// Minimum free disk bytes enforced before extraction.
    pub min_free_bytes: u64,
    /// Skip official Google storage URL domain restriction (offline tests only).
    pub skip_official_url_check: bool,
    /// Path to `escape-agent` / `escape-agent` binary for `escape-agent mcp` stdio bridging.
    pub mcp_bridge_exe: Option<PathBuf>,
    /// Serialize `session/prompt` turns across sessions (`true` protects consumer rate limits).
    pub serialize_prompts: bool,
    /// Extra child environment pairs applied on runtime spawns (test overrides / custom CA).
    pub extra_env: Vec<(String, String)>,
    /// Profile identifier hash seed (`"default"` in production).
    pub profile_id: String,
    /// Optional explicit user `$HOME` for linking `~/.gemini` skills/MCP config.
    pub user_home: Option<PathBuf>,
    /// Serve `fs/read_text_file` directly through the confined client reader.
    pub client_file_reads: bool,
    /// Idle timeout for `session/prompt` (resets on updates/requests; paused while awaiting user replies).
    pub prompt_idle_timeout: Duration,
}

impl AntigravityAcpConfig {
    /// Builds default configuration storing isolated state under `state_dir`.
    #[must_use]
    pub fn new(state_dir: PathBuf) -> Self {
        let managed_dir = state_dir.join("antigravity-runtime");
        Self {
            state_dir,
            managed_dir,
            configured_binary: None,
            manifest_base_url: ANTIGRAVITY_CLI_MANIFEST_BASE.to_owned(),
            min_free_bytes: MIN_INSTALL_FREE_BYTES,
            skip_official_url_check: false,
            mcp_bridge_exe: None,
            serialize_prompts: true,
            extra_env: Vec::new(),
            profile_id: "default".to_owned(),
            user_home: None,
            client_file_reads: true,
            prompt_idle_timeout: Duration::from_secs(600),
        }
    }
}

/// Optional multimodal/context attachment attached to a prompt turn.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromptAttachment {
    /// Declared MIME type (`image/png`, `application/pdf`, `text/plain`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime_type: Option<String>,
    /// Optional human filename.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    /// Local path when referencing a file on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    /// Base64 data payload for inline images/audio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base64_data: Option<String>,
    /// UTF-8 inline text content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text_utf8: Option<String>,
}

/// Snapshot of a pending permission approval request awaiting user reply.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingPermissionSnapshot {
    /// Manager-assigned request id (`perm_<n>`).
    pub request_id: String,
    /// ACP session id.
    pub session_id: String,
    /// ACP tool call id.
    pub tool_call_id: String,
    /// Display title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Coarse tool kind (`execute`, `edit`, ...).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Full untruncated command when `kind == "execute"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Backing MCP server name when `rawInput.ServerName` is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_server_name: Option<String>,
    /// Backing MCP tool name when `rawInput.ToolName` or `toolCall.name` is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_tool_name: Option<String>,
    /// Available choices (plus any extracted `agy.security.warning`).
    pub options: Vec<PermissionChoiceSnapshot>,
}

/// Permission option enriched with optional extracted security warning.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionChoiceSnapshot {
    /// Wire `optionId`.
    pub option_id: String,
    /// Option label.
    pub name: String,
    /// Option kind (`allow_once`, `allow_always`, `reject_once`, `reject_always`).
    pub kind: String,
    /// Optional warning string from `agy.security.warning`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub security_warning: Option<String>,
}

/// Snapshot of a pending interactive question (`interaction_*` or `ask_question` form).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingQuestionSnapshot {
    /// Manager-assigned request id (`ques_<n>`).
    pub request_id: String,
    /// ACP session id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Normalized ordered questions.
    pub questions: Vec<NormalizedQuestion>,
    /// Prompt banner message, if provided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Public state summary for a managed ACP session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpSessionSummary {
    /// Antigravity ACP session identifier.
    pub session_id: String,
    /// Session workspace root.
    pub cwd: PathBuf,
    /// Current permission mode enforced client-side (`default`, `auto`, `auto_edit`, `yolo`).
    pub mode_id: String,
    /// Current config options reported by the agent.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub config_options: Vec<Value>,
    /// True once `INVALID_THINKING_SIGNATURE` damaged conversation history.
    pub broken: bool,
    /// True when the ACP runtime advertised and accepted `_meta.antigravity.systemPrompt.append`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub system_prompt_appended: bool,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(v: &bool) -> bool {
    !*v
}

/// Outcome returned by [`super::AntigravityAcpManager::send_prompt`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpPromptOutcome {
    /// Effective session id that ran this prompt (changes if broken session auto-recovered).
    pub session_id: String,
    /// Wire stop reason (`end_turn`, `cancelled`, `refusal`, `max_tokens`, ...).
    pub stop_reason: String,
    /// True when the manager opened a fresh ACP session to recover from a broken one.
    pub recovered_from_broken: bool,
    /// Classified failure extracted from conversation SQLite logs, when present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<TurnOutcomeClassification>,
    /// Next healthy ACP profile activated automatically when quota/rate-limit triggered rotation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotated_to_profile: Option<String>,
}

/// Public snapshot of one isolated Antigravity ACP profile in the account pool.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AcpProfileSnapshot {
    /// Stable profile slug (`"default"`, `"work"`, etc.).
    pub id: String,
    /// Optional user-facing label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// True if currently selected for new/active ACP turns.
    pub active: bool,
    /// True when OAuth token file (or configured API key on active profile) exists.
    pub signed_in: bool,
    /// Configured authentication method for this profile.
    pub auth_method: AntigravityAuthMethod,
    /// Epoch ms until which this profile is cooling down due to quota/rate limit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_until_ms: Option<i64>,
    /// Optional cooldown cause (`quota_exhausted`, `rate_limited`, `validation_required`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cooldown_reason: Option<String>,
    /// Failure count recorded while cooling down (omitted when zero).
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub failures: u32,
    /// Cached quota usage report for this profile, if probed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AntigravityUsageReport>,
}

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_zero_u32(v: &u32) -> bool {
    *v == 0
}

/// OAuth / login progress state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AuthProgressStatus {
    /// Idle (not currently authenticating).
    Idle,
    /// Waiting for user browser consent or pasted remote code.
    Pending,
    /// Authentication completed cleanly.
    Authenticated,
    /// Last authentication attempt failed.
    Failed,
    /// User cancelled authentication.
    Cancelled,
}

/// Public snapshot of an ongoing or completed ACP login flow.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthFlowSnapshot {
    /// Current flow status.
    pub status: AuthProgressStatus,
    /// Method being authenticated.
    pub method: AntigravityAuthMethod,
    /// Verified Google OAuth URL for browser launch, when intercepted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_url: Option<String>,
    /// Whether callback lands on loopback or remote confirmation code page.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_kind: Option<LoginRedirectKind>,
    /// Optional failure reason.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Combined health & status snapshot for `/api/antigravity/acp/status`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AntigravityAcpStatus {
    /// Whether a compatible `agy` binary (>= 1.5.1) was resolved right now.
    pub available: bool,
    /// Resolved executable path, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<PathBuf>,
    /// Resolution source (`configured`, `path`, `managed`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<RuntimeSource>,
    /// Resolved CLI semver string, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// True when resolved binary was initialized and currently alive.
    pub connected: bool,
    /// True when a stored OAuth token exists or API key is configured.
    pub signed_in: bool,
    /// Configured auth method.
    pub auth_method: AntigravityAuthMethod,
    /// Managed installation progress / state.
    pub install: InstallState,
    /// Active or recent auth flow state.
    pub auth_flow: AuthFlowSnapshot,
    /// Active sessions managed by this instance.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sessions: Vec<AcpSessionSummary>,
    /// Pending permission prompts awaiting reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_permissions: Vec<PendingPermissionSnapshot>,
    /// Pending user questions awaiting reply.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pending_questions: Vec<PendingQuestionSnapshot>,
    /// Cached account quota usage report, populated by explicit user refresh.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<AntigravityUsageReport>,
    /// Currently selected profile identifier in the ACP multi-profile pool.
    pub active_profile_id: String,
    /// Isolated ACP account profiles managed in this workspace's state dir.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub profiles: Vec<AcpProfileSnapshot>,
}

/// Real-time events broadcast by [`super::AntigravityAcpManager::subscribe`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum AcpManagerEvent {
    /// Normalized ACP `session/update` notification payload.
    SessionUpdate {
        /// ACP session id.
        #[serde(rename = "sessionID")]
        session_id: String,
        /// Serialized `SessionUpdate` JSON value.
        update: Value,
    },
    /// Agent requested tool execution permission.
    PermissionRequested {
        /// Pending permission card details.
        request: PendingPermissionSnapshot,
    },
    /// Permission request was answered or cleared.
    PermissionResolved {
        /// Manager-assigned request id.
        #[serde(rename = "requestID")]
        request_id: String,
    },
    /// Agent asked a question (`interaction_*` or `elicitation/create`).
    QuestionRequested {
        /// Pending question card details.
        request: PendingQuestionSnapshot,
    },
    /// Question request was answered or cancelled.
    QuestionResolved {
        /// Manager-assigned request id.
        #[serde(rename = "requestID")]
        request_id: String,
    },
    /// Turn completed cleanly.
    TurnCompleted {
        /// ACP session id.
        #[serde(rename = "sessionID")]
        session_id: String,
        /// ACP stop reason.
        #[serde(rename = "stopReason")]
        stop_reason: String,
    },
    /// Turn halted with classified SQLite/RPC failure.
    TurnFailed {
        /// ACP session id.
        #[serde(rename = "sessionID")]
        session_id: String,
        /// Detailed failure classification.
        failure: TurnOutcomeClassification,
    },
    /// Active ACP profile changed manually or via automatic quota/rate-limit rotation.
    ProfileSwitched {
        /// Newly activated profile identifier.
        #[serde(rename = "profileID")]
        profile_id: String,
        /// Reason for switching (`selected`, `created`, `quota_exhausted`, `rate_limited`, `manual_rotate`).
        reason: String,
    },
    /// Quota usage report updated for an ACP profile.
    UsageUpdated {
        /// Profile identifier.
        #[serde(rename = "profileID")]
        profile_id: String,
        /// Refreshed usage report.
        report: AntigravityUsageReport,
    },
}
