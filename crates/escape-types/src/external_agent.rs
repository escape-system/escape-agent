//! Shared contracts for external subscription-backed coding agents (ACP & vendor CLIs).
//!
//! These types remove stringly-typed provider names, MCP server identifiers,
//! auth method labels, and event names duplicated across `escape-antigravity`,
//! `escape-runtime`, `escape-server`, and `escape-cli`.
//!
//! Rules:
//! - Optional JSON fields are omitted, never `null`.
//! - Existing `antigravity-acp` provider IDs and `antigravity.acp.*` SSE event
//!   names stay exact for wire compatibility.

use serde::{Deserialize, Serialize};

/// Canonical provider identifier for the official `agy acp` runtime.
pub const ANTIGRAVITY_ACP_PROVIDER_ID: &str = "antigravity-acp";

/// Canonical provider identifier for the Claude Code subscription-backed ACP runtime.
pub const CLAUDE_ACP_PROVIDER_ID: &str = "claude-acp";

/// Canonical provider identifier for the `OpenAI` Codex CLI subscription-backed runtime.
pub const CODEX_ACP_PROVIDER_ID: &str = "codex-acp";

/// Canonical provider identifier for the official Gemini CLI ACP runtime.
pub const GEMINI_CLI_ACP_PROVIDER_ID: &str = "gemini-cli";

/// Canonical provider identifier for the GitHub Copilot CLI ACP runtime.
pub const COPILOT_ACP_PROVIDER_ID: &str = "copilot-acp";

/// Canonical provider identifier for the Kiro CLI ACP runtime.
pub const KIRO_ACP_PROVIDER_ID: &str = "kiro-acp";

/// Canonical provider identifier for the Goose CLI ACP runtime.
pub const GOOSE_ACP_PROVIDER_ID: &str = "goose-acp";

/// Default MCP bridge server name injected into external agent runtimes.
pub const MCP_BRIDGE_SERVER_NAME: &str = "escape-agent";

/// Orchestration-only MCP bridge server name injected when direct tools are restricted.
pub const MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME: &str = "escape-agent-orchestrator";

/// Session metadata key for legacy Antigravity ACP session continuity.
pub const ACP_SESSION_ID_METADATA_KEY: &str = "acpSessionID";

/// Session metadata key for the ACP policy signature used to detect stale sessions.
pub const ACP_POLICY_SIGNATURE_METADATA_KEY: &str = "acpPolicySignature";

/// Session metadata key for generalized external-agent session continuity.
pub const EXTERNAL_SESSION_METADATA_KEY: &str = "externalSession";

/// Policy-key segment identifying a compaction harness turn (never reattachable).
pub const COMPACTION_POLICY_SEGMENT: &str = "agent=compaction";

/// Returns `true` when `name` matches one of Escape Agent's MCP bridge server names.
#[must_use]
pub fn is_escape_mcp_server_name(name: &str) -> bool {
    matches!(
        name,
        MCP_BRIDGE_SERVER_NAME | MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME
    )
}

/// Formats `epoch_ms` as a UTC `YYYY-MM-DD` date string (Howard Hinnant's `civil_from_days`).
#[must_use]
pub fn utc_date_ymd(epoch_ms: i64) -> String {
    let days = epoch_ms.div_euclid(86_400_000);
    let (year, month, day) = civil_from_days(days);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Converts days since the Unix epoch (`1970-01-01`) into `(year, month, day)`.
#[must_use]
pub fn civil_from_days(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if month <= 2 { year + 1 } else { year };
    (year, month, day)
}

/// SSE event name constants for the Antigravity ACP control plane (wire-compatible).
pub mod acp_events {
    pub const SESSION_UPDATE: &str = "antigravity.acp.session_update";
    pub const PERMISSION_REQUESTED: &str = "antigravity.acp.permission_requested";
    pub const PERMISSION_RESOLVED: &str = "antigravity.acp.permission_resolved";
    pub const QUESTION_REQUESTED: &str = "antigravity.acp.question_requested";
    pub const QUESTION_RESOLVED: &str = "antigravity.acp.question_resolved";
    pub const TURN_COMPLETED: &str = "antigravity.acp.turn_completed";
    pub const TURN_FAILED: &str = "antigravity.acp.turn_failed";
    pub const PROFILE_SWITCHED: &str = "antigravity.acp.profile_switched";
    pub const USAGE_UPDATED: &str = "antigravity.acp.usage_updated";
}

/// Vendor/driver family for an external subscription-backed coding agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalAgentKind {
    Antigravity,
    ClaudeCode,
    Codex,
    GeminiCli,
    Copilot,
    Kiro,
    Goose,
    Registry,
    Custom,
}

/// Wire protocol spoken between Escape Agent and the official vendor runtime.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalAgentProtocol {
    /// Agent Client Protocol v1 over JSON-RPC 2.0 stdio.
    AcpV1,
    /// Vendor-native JSON-RPC app-server (e.g. `codex app-server`).
    CodexAppServer,
}

/// Authentication mechanism delegated entirely to the official vendor CLI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalAgentAuthKind {
    OAuthBrowser,
    DeviceCode,
    CliLogin,
    ApiKey,
    AgentPlatform,
    EnvKey,
}

/// Declarative description of one authentication method supported by an external agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentAuthDescriptor {
    pub id: String,
    pub kind: ExternalAgentAuthKind,
    pub label: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub uses_browser: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub requires_gcp_project: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// Declarative descriptor for a supported external subscription-backed coding agent.
///
/// Used by server discovery routes, the integration registry, and the web UI so
/// adding a new official ACP/CLI runtime never requires hardcoding names in UI code.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentDescriptor {
    pub id: String,
    pub provider_id: String,
    pub display_name: String,
    pub vendor: String,
    pub kind: ExternalAgentKind,
    pub protocol: ExternalAgentProtocol,
    pub description: String,
    pub binary_names: Vec<String>,
    pub default_args: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub registry_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub min_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub install_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub docs_url: Option<String>,
    pub tos_safe: bool,
    pub control_plane_route: String,
    pub subscription_plans: Vec<String>,
    pub auth_methods: Vec<ExternalAgentAuthDescriptor>,
}

/// Runtime availability state reported honestly by discovery probes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ExternalAgentAvailability {
    Ready,
    AuthRequired,
    NotInstalled,
    TooOld,
    Unavailable,
    Error,
}

/// Live status snapshot for one external subscription-backed agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(clippy::struct_excessive_bools)]
pub struct ExternalAgentStatus {
    pub descriptor: ExternalAgentDescriptor,
    pub availability: ExternalAgentAvailability,
    pub installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub binary_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    pub signed_in: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_profile_id: Option<String>,
    pub profile_count: usize,
    pub can_install: bool,
    pub can_manage_profiles: bool,
    pub can_refresh_usage: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// Typed envelope metadata persisted alongside a session bound to an external runtime.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalSessionBinding {
    pub provider_id: String,
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub policy_signature: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_server_name_check_matches_canonical_names() {
        assert!(is_escape_mcp_server_name(MCP_BRIDGE_SERVER_NAME));
        assert!(is_escape_mcp_server_name(
            MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME
        ));
        assert!(!is_escape_mcp_server_name("other-mcp"));
        assert!(!is_escape_mcp_server_name(""));
    }

    #[test]
    fn formats_utc_dates_from_epoch_millis() {
        assert_eq!(utc_date_ymd(0), "1970-01-01");
        assert_eq!(utc_date_ymd(1_700_000_000_000), "2023-11-14");
        assert_eq!(utc_date_ymd(1_798_329_600_000), "2026-12-27");
        assert_eq!(civil_from_days(0), (1970, 1, 1));
        assert_eq!(civil_from_days(20_819), (2027, 1, 1));
    }

    #[test]
    fn external_agent_status_omits_absent_optional_fields() {
        let status = ExternalAgentStatus {
            descriptor: ExternalAgentDescriptor {
                id: CLAUDE_ACP_PROVIDER_ID.to_owned(),
                provider_id: CLAUDE_ACP_PROVIDER_ID.to_owned(),
                display_name: "Claude Code (ACP)".to_owned(),
                vendor: "Anthropic".to_owned(),
                kind: ExternalAgentKind::ClaudeCode,
                protocol: ExternalAgentProtocol::AcpV1,
                description: "Official Claude Code subscription runtime".to_owned(),
                binary_names: vec!["claude-agent-acp".to_owned()],
                default_args: Vec::new(),
                registry_id: Some("claude-agent-acp".to_owned()),
                min_version: None,
                recommended_version: None,
                install_hint: None,
                login_command: None,
                docs_url: None,
                tos_safe: true,
                control_plane_route: "/api/agents/claude-acp".to_owned(),
                subscription_plans: vec!["Claude Pro / Max".to_owned()],
                auth_methods: Vec::new(),
            },
            availability: ExternalAgentAvailability::NotInstalled,
            installed: false,
            binary_path: None,
            installed_version: None,
            signed_in: false,
            active_profile_id: None,
            profile_count: 0,
            can_install: false,
            can_manage_profiles: false,
            can_refresh_usage: false,
            message: None,
        };
        let encoded = serde_json::to_string(&status).expect("serialize");
        assert!(!encoded.contains("null"));
        assert!(encoded.contains("\"claude-acp\""));
    }
}
