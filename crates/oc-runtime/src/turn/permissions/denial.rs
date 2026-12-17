//! Structured policy denial construction, model-visible message suffixing,
//! tool-part metadata, and durable `policy.denied` event emission.

use oc_types::message::StructuredError;
use oc_types::payload::PolicyDenied;
use oc_types::{PolicyAlternative, PolicyDenial};
use serde_json::{Map, Value};

use crate::runtime::Runtime;
use crate::turn::types::{PendingToolCall, ToolOutcome};

use super::actions::normalize_tool_name;

const SHELL_SEARCH_BINS: &[&str] = &[
    "rg", "grep", "fgrep", "egrep", "find", "fd", "cat", "bat", "head", "tail", "sed", "awk", "ls",
    "tree", "nl",
];

const SHELL_SEARCH_HINT: &str = " Use structured tools (`read`, `glob`, `grep`, `code_intel`; pass `no_ignore: true` to `grep`/`glob` for gitignored paths like `node_modules`) instead of shell file/search commands (use `code_intel(operation=\"git\")` for read-only git checks).";

/// Appends the machine-readable reason code and remediation to a model-visible
/// error message. Idempotent when the suffix is already present.
pub(in crate::turn) fn append_denial_suffix(message: &str, denial: &PolicyDenial) -> String {
    let tag = format!("[reason_code={}", denial.reason_code);
    if message.contains(&tag) {
        return message.to_owned();
    }
    format!(
        "{message} [reason_code={}; {}]",
        denial.reason_code,
        denial.alternative.description.trim()
    )
}

/// Tool-part metadata carrying the structured `PolicyDenial`.
pub(in crate::turn) fn policy_metadata(denial: &PolicyDenial) -> Map<String, Value> {
    let mut metadata = Map::new();
    metadata.insert(
        "policy".to_owned(),
        serde_json::to_value(denial).unwrap_or(Value::Null),
    );
    metadata
}

/// Builds a failed tool outcome with `metadata.policy` and the suffixed message.
pub(in crate::turn) fn policy_failure_outcome(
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

/// Builds a bridge `ToolError` with `metadata.policy` and the suffixed message.
pub(in crate::turn) fn policy_tool_error(denial: &PolicyDenial) -> oc_tools::ToolError {
    oc_tools::ToolError::new(append_denial_suffix(&denial.message, denial))
        .with_metadata(Value::Object(policy_metadata(denial)))
}

/// Emits the durable `policy.denied` v1 event once for one denied call.
#[allow(clippy::too_many_arguments)]
pub(in crate::turn) async fn emit_policy_denied(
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

/// Permission rule deny (`permission_rule_denied`, `external_directory_denied`,
/// or `shell_search_builtin_deny`).
pub(in crate::turn) fn denied_permission(
    tool: &str,
    agent: &str,
    action: &str,
    resource: &str,
    source: &str,
) -> PolicyDenial {
    let hint = if normalize_tool_name(action) == "shell" && matches!(agent, "explore" | "heavy") {
        SHELL_SEARCH_HINT
    } else {
        ""
    };
    let message = format!("Permission denied for {action} on {resource}.{hint}");
    if action == "external_directory" {
        return PolicyDenial::new(
            "external_directory_denied",
            action,
            resource,
            PolicyAlternative::permission(
                "Grant `external_directory` permission or use a path inside the session directory.",
            ),
            message,
            source,
        )
        .with_tool(tool);
    }
    if source == "builtin" {
        return PolicyDenial::new(
            "shell_search_builtin_deny",
            action,
            resource,
            PolicyAlternative::tool("code_intel", "Use code_intel/read/glob/grep for search."),
            message,
            "builtin",
        )
        .with_tool(tool);
    }
    PolicyDenial::new(
        "permission_rule_denied",
        action,
        resource,
        PolicyAlternative::permission(
            "Ask the user to grant permission or update the permission rule for this action/resource.",
        ),
        message,
        source,
    )
    .with_tool(tool)
}

/// User rejected a permission ask (`user_denied`).
pub(in crate::turn) fn denied_by_user(
    tool: &str,
    action: &str,
    resource: &str,
    message: String,
) -> PolicyDenial {
    let message = if message.trim().is_empty() {
        format!("Permission denied for {action} on {resource}.")
    } else {
        message
    };
    PolicyDenial::new(
        "user_denied",
        action,
        resource,
        PolicyAlternative::permission(
            "Ask the user to allow this action with a session permission rule or saved rule.",
        ),
        message,
        "user",
    )
    .with_tool(tool)
}

/// Shell guard hardline/interceptor deny (`shell_guard_denied`).
pub(in crate::turn) fn denied_by_shell_guard(
    tool: &str,
    action: &str,
    resource: &str,
    reason: &str,
) -> PolicyDenial {
    PolicyDenial::new(
        "shell_guard_denied",
        action,
        resource,
        PolicyAlternative::none(
            "Use a safe non-destructive command or the job conveyor instead of blocked shell commands.",
        ),
        reason.to_owned(),
        "builtin",
    )
    .with_tool(tool)
}

/// Pre-tool shell guard check for `shell`/`lane`/`job` commands.
pub(in crate::turn) fn shell_guard_denial(
    tool: &str,
    input: &Map<String, Value>,
) -> Option<PolicyDenial> {
    let mut commands: Vec<&str> = Vec::new();
    match normalize_tool_name(tool) {
        "shell" | "lane" => {
            if let Some(command) = input.get("command").and_then(Value::as_str) {
                commands.push(command);
            }
        }
        "job" => {
            if let Some(command) = input.get("command").and_then(Value::as_str) {
                commands.push(command);
            }
            if let Some(items) = input.get("commands").and_then(Value::as_array) {
                for item in items.iter().filter_map(Value::as_str) {
                    commands.push(item);
                }
            }
        }
        _ => return None,
    }
    for command in commands {
        let trimmed = command.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Err(reason) = oc_tools::shell_guard::check_shell_command(trimmed) {
            return Some(denied_by_shell_guard(tool, "process.exec", trimmed, reason));
        }
    }
    None
}

/// Complex Level >= 2 side-effect mutation restriction
/// (`complex_side_effect_denied`, delegate alternative).
pub(in crate::turn) fn denied_by_complex_side_effect(
    tool: &str,
    input: &Map<String, Value>,
    directory: &str,
    level: u8,
) -> PolicyDenial {
    let resource = complex_side_effect_resource(tool, input, directory);
    let message = format!(
        "Tool {tool:?} is disabled for the root orchestrator (depth 0) in Complex Level {level} mode. \
         Delegate codebase exploration, file edits, and shell commands by opening persistent \
         coordinator `subagent(agent=\"organizer\", ...)` (or a focused worker `subagent`)."
    );
    PolicyDenial::new(
        "complex_side_effect_denied",
        "fs.write",
        resource,
        PolicyAlternative::delegate("organizer", "Delegate the edit."),
        message,
        "complex",
    )
    .with_tool(tool)
}

fn complex_side_effect_resource(tool: &str, input: &Map<String, Value>, directory: &str) -> String {
    match normalize_tool_name(tool) {
        "write" | "edit" => trimmed_field(input, "path").unwrap_or(directory).to_owned(),
        "patch" => input
            .get("patchText")
            .and_then(Value::as_str)
            .and_then(|text| oc_tools::patch::patch_targets(text).into_iter().next())
            .unwrap_or_else(|| directory.to_owned()),
        "symbol_edit" => {
            let value = Value::Object(input.clone());
            crate::snapshot::symbol_edit_target_path(&value).unwrap_or_else(|| directory.to_owned())
        }
        _ => ["path", "url", "query"]
            .iter()
            .find_map(|key| trimmed_field(input, key))
            .unwrap_or("*")
            .to_owned(),
    }
}

fn trimmed_field<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

/// Whether a shell command contains a builtin-denied shell-search utility in
/// any pipeline segment or nested payload.
pub(in crate::turn) fn command_uses_shell_search(resource: &str) -> bool {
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
            if command_has_shell_search_bin(&command) {
                return true;
            }
        }
    }
    false
}

fn command_has_shell_search_bin(command: &str) -> bool {
    let tokens = crate::turn::verify::tokenize_shell(command);
    let start = crate::turn::verify::strip_command_wrappers(&tokens);
    let Some(token) = tokens.get(start) else {
        return false;
    };
    let bin = std::path::Path::new(&token.to_ascii_lowercase())
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
        .unwrap_or_default();
    SHELL_SEARCH_BINS.contains(&bin.as_str())
}
