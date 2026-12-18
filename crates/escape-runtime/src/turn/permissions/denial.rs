//! Structured policy denial helpers (thin wrappers over the capability PDP
//! denial constructors) plus durable `policy.denied` emission.

use escape_types::PolicyDenial;
use escape_types::message::StructuredError;
use escape_types::payload::PolicyDenied;

use crate::runtime::Runtime;
use crate::turn::types::{PendingToolCall, ToolOutcome};

#[allow(unused_imports)]
pub(crate) use crate::capability::{
    append_denial_suffix, denied_by_complex_side_effect, denied_by_shell_guard, denied_by_user,
    denied_permission, policy_error_kind, policy_metadata, policy_tool_error, shell_guard_denial,
};

/// Whether a shell command contains a builtin-denied shell-search utility in
/// any pipeline segment or nested payload.
pub(crate) fn command_uses_shell_search(resource: &str) -> bool {
    let normalized = crate::turn::verify::strip_inert_heredocs(resource);
    for segment in crate::turn::verify::split_shell_pipeline_segments(&normalized) {
        let trimmed = segment.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if segment.piped_from_prev && crate::turn::verify::is_piped_stream_shaper(trimmed) {
            continue;
        }
        for command in std::iter::once(trimmed.to_owned())
            .chain(crate::turn::verify::nested_shell_commands(trimmed))
        {
            let tokens = crate::turn::verify::tokenize_shell(&command);
            let start = crate::turn::verify::strip_command_wrappers(&tokens);
            let Some(token) = tokens.get(start) else {
                continue;
            };
            let bin = std::path::Path::new(&token.to_ascii_lowercase())
                .file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
                .unwrap_or_default();
            if [
                "rg", "grep", "fgrep", "egrep", "find", "fd", "cat", "bat", "head", "tail", "sed",
                "awk", "ls", "tree", "nl",
            ]
            .contains(&bin.as_str())
            {
                return true;
            }
        }
    }
    false
}

/// Builds a failed tool outcome with `metadata.policy` and the suffixed message.
pub(crate) fn policy_failure_outcome(
    call: PendingToolCall,
    error_kind: &str,
    denial: &PolicyDenial,
    executed: bool,
) -> ToolOutcome {
    ToolOutcome::Failed {
        index: call.index,
        input: call.input,
        error: StructuredError::new(error_kind, append_denial_suffix(&denial.message, denial)),
        content: None,
        metadata: Some(policy_metadata(denial)),
        executed,
    }
}

/// Emits the durable `policy.denied` v1 event once for one denied call.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn emit_policy_denied(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    assistant_message_id: Option<&str>,
    tool_call_id: Option<&str>,
    fallback_tool: &str,
    denial: &PolicyDenial,
) {
    let payload = PolicyDenied {
        session_id: session.to_owned(),
        assistant_message_id: assistant_message_id.map(str::to_owned),
        tool_call_id: tool_call_id.map(str::to_owned),
        tool: denial
            .tool
            .clone()
            .unwrap_or_else(|| fallback_tool.to_owned()),
        action: denial.action.clone(),
        resource: denial.resource.clone(),
        reason_code: denial.reason_code.clone(),
        alternative: denial.alternative.clone(),
        message: denial.message.clone(),
        source: denial.source.clone(),
        mission_id: None,
    };
    if let Err(error) = runtime.emit(session, directory, payload).await {
        tracing::warn!(
            session = %session,
            tool = %fallback_tool,
            reason_code = %denial.reason_code,
            error = %error,
            "could not publish durable policy.denied event"
        );
    }
}
