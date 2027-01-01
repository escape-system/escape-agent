use std::path::PathBuf;
use std::sync::Arc;

use escape_config::Effect as ConfigEffect;
use escape_tools::{Tool, ToolContext, ToolDefinition, ToolError, ToolResult};
use escape_types::message::StructuredError;
use escape_types::{MessageId, SessionInfo};
use serde_json::{Map, Value};

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::permissions::{
    authorize_tool_call, denied_by_complex_side_effect, emit_policy_denied, policy_tool_error,
    tool_action,
};
use super::session::{
    is_complex_root_restricted_tool, is_orchestrator_allowed_job_action,
    is_orchestrator_blocked_tool, is_root_restricted_tool_for,
};
use super::tools::{
    build_shell_run_config, maybe_attach_post_edit_intelligence, record_tree_verification_for_tool,
    redact_metadata, redact_structured_error, strip_expectation_with_schema,
    tool_content_with_limit,
};
use super::types::{AuthFailure, PendingToolCall, ResolvedTurn, ToolOutcome};
use crate::capability;

struct StripSettleGuard {
    observer: Option<Arc<escape_observer::ObserverEngine>>,
    call_id: String,
    settled: bool,
}

impl StripSettleGuard {
    fn disarm(&mut self) {
        self.settled = true;
    }
}

impl Drop for StripSettleGuard {
    fn drop(&mut self) {
        if self.settled {
            return;
        }
        if let Some(engine) = self.observer.as_deref() {
            engine.observe_settle(
                &self.call_id,
                escape_observer::StripState::Error,
                Some("dropped"),
            );
        }
    }
}

struct PreparedBridgeTool {
    turn: ResolvedTurn,
    tool: Arc<dyn Tool>,
    input_map: Map<String, Value>,
    sanitized_input: Value,
    pending: PendingToolCall,
    cancel: Arc<CancelToken>,
    root_tools_mode: escape_config::RootToolsMode,
    heavy_primary: bool,
}

/// Whether `name` is one of Escape Agent's orchestration/coordination tools
/// exposed on the runtime MCP bridge.
///
/// Direct workspace/execution tools (`read`, `glob`, `grep`, `code_intel`,
/// `edit`, `patch`, `symbol_edit`, `write`, `shell`, `job`, `lane`, `lsp`) are
/// deliberately excluded: they must go through the normal permission/PDP path
/// rather than being auto-allowed as orchestration calls.
#[must_use]
pub fn is_orchestration_mcp_tool(name: &str) -> bool {
    matches!(
        name,
        "subagent"
            | "subagent_model"
            | "talk"
            | "roster"
            | "session_write"
            | "digest"
            | "key_health"
            | "goal_set"
            | "goal_update"
            | "goal_complete"
            | "goal_status"
            | "box_list"
            | "box_read"
            | "box_write"
            | "box_edit"
            | "box_search"
            | "box_meta"
            | "box_delete"
            | "compact_context"
            | "skill"
            | "skill_write"
            | "skill_lint"
            | "automation_create"
            | "automation_list"
            | "automation_pause"
            | "automation_resume"
            | "automation_delete"
    )
}

fn is_orchestration_bridge_tool(name: &str) -> bool {
    is_orchestration_mcp_tool(name)
}

fn is_bridge_exposed_tool(
    name: &str,
    include_direct_tools: bool,
    root_tools_mode: escape_config::RootToolsMode,
    allow_readonly_job: bool,
) -> bool {
    let normalized = name.trim().to_ascii_lowercase();
    if is_orchestration_bridge_tool(&normalized) {
        return true;
    }
    if normalized == "job"
        && (root_tools_mode == escape_config::RootToolsMode::Orchestrator || allow_readonly_job)
    {
        return true;
    }
    if !include_direct_tools {
        return false;
    }
    match root_tools_mode {
        escape_config::RootToolsMode::Full => {
            matches!(normalized.as_str(), "job" | "lane" | "shell")
        }
        escape_config::RootToolsMode::Readonly => {
            matches!(normalized.as_str(), "job" | "lane" | "shell")
                && !is_complex_root_restricted_tool(&normalized)
        }
        escape_config::RootToolsMode::Orchestrator => normalized == "job",
    }
}
