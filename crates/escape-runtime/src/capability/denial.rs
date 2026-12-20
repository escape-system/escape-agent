//! Structured policy-denial construction shared by the single PDP and its
//! adapters (`docs/34-mission-runtime.md` §5.2.2, P0-5).

use escape_types::{PolicyAlternative, PolicyDenial};
use serde_json::{Map, Value};

use super::types::{CapabilityDenial, CapabilityIntent};

const SHELL_SEARCH_BINS: &[&str] = &[
    "rg", "grep", "fgrep", "egrep", "find", "fd", "cat", "bat", "head", "tail", "sed", "awk", "ls",
    "tree", "nl",
];

const SHELL_SEARCH_HINT: &str = " Use structured tools (`read`, `glob`, `grep`, `code_intel`; pass `no_ignore: true` to `grep`/`glob` for gitignored paths like `node_modules`) instead of shell file/search commands (use `code_intel(operation=\"git\")` for read-only git checks).";

/// Appends the machine-readable reason code and remediation to a model-visible
/// error message. Idempotent when the suffix is already present.
pub(crate) fn append_denial_suffix(message: &str, denial: &PolicyDenial) -> String {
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
pub(crate) fn policy_metadata(denial: &PolicyDenial) -> Map<String, Value> {
    let mut metadata = Map::new();
    metadata.insert(
        "policy".to_owned(),
        serde_json::to_value(denial).unwrap_or(Value::Null),
    );
    metadata
}

/// Builds a bridge `ToolError` with `metadata.policy` and the suffixed message.
pub(crate) fn policy_tool_error(denial: &PolicyDenial) -> escape_tools::ToolError {
    escape_tools::ToolError::new(append_denial_suffix(&denial.message, denial))
        .with_metadata(Value::Object(policy_metadata(denial)))
}

/// Maps a denial reason code onto the compatible `StructuredError` kind.
#[must_use]
pub fn policy_error_kind(reason_code: &str) -> &'static str {
    match reason_code {
        "complex_side_effect_denied" | "complex_orchestrator_tool_denied" => {
            "ComplexModePolicyError"
        }
        "protected_artifact" | "shell_guard_denied" => "PolicyGuardError",
        _ => "PermissionDeniedError",
    }
}

/// Permission rule deny (`permission_rule_denied`, `external_directory_denied`,
/// or `shell_search_builtin_deny`).
pub(crate) fn denied_permission(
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
pub(crate) fn denied_by_user(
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
pub(crate) fn denied_by_shell_guard(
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
pub(crate) fn shell_guard_denial(tool: &str, input: &Map<String, Value>) -> Option<PolicyDenial> {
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
        if let Err(reason) = escape_tools::shell_guard::check_shell_command(trimmed) {
            return Some(denied_by_shell_guard(tool, "process.exec", trimmed, reason));
        }
    }
    None
}

/// Complex Level >= 2 side-effect mutation restriction
/// (`complex_side_effect_denied`, delegate alternative).
pub(crate) fn denied_by_complex_side_effect(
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

/// Pure `orchestrator` root-mode denial for non-mutation direct execution tools
/// (`read`, `glob`, `grep`, `code_intel`, `shell`, `lane`, mutating `job` actions).
pub(crate) fn denied_by_complex_orchestrator_tool(
    tool: &str,
    input: &Map<String, Value>,
    directory: &str,
    level: u8,
) -> PolicyDenial {
    let action = if normalize_tool_name(tool) == "job" {
        trimmed_field(input, "action").unwrap_or("job").to_owned()
    } else {
        super::actions::tool_action(tool).to_owned()
    };
    let resource = if normalize_tool_name(tool) == "job" {
        action.clone()
    } else {
        complex_side_effect_resource(tool, input, directory)
    };
    let label = if normalize_tool_name(tool) == "job" {
        format!("job(action={action:?})")
    } else {
        format!("Tool {tool:?}")
    };
    let message = format!(
        "{label} is disabled for the root orchestrator (depth 0, rootTools=orchestrator, Complex Level {level}). \
         Delegate code reading, searching, edits, shell commands, and build jobs to a scoped class \
         `subagent(agent=\"organizer\", ...)` (or focused worker `subagent`)."
    );
    PolicyDenial::new(
        "complex_orchestrator_tool_denied",
        action,
        resource,
        PolicyAlternative::delegate(
            "organizer",
            "Delegate execution to a class organizer (e.g. research or implementation).",
        ),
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
            .and_then(|text| {
                escape_tools::capability::patch_target_paths(text)
                    .into_iter()
                    .next()
            })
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

/// Capability profile denial (`capability_not_in_profile`, `capability_profile`
/// source, delegate alternative) or manifest live/protected path denial
/// (`live_path_protected`, `manifest_live_path` source, `job` deploy
/// alternative).
pub(crate) fn capability_denial(
    tool: &str,
    intent: &CapabilityIntent,
    denial: &CapabilityDenial,
) -> PolicyDenial {
    if let CapabilityDenial::InvalidManifest(_) = denial {
        return PolicyDenial::new(
            "workspace_manifest_invalid",
            intent.action.as_str(),
            intent.resource.clone(),
            PolicyAlternative::permission(
                "Inspect and fix `.escape-agent/workspace.json` (read-only tools remain allowed), then retry.",
            ),
            denial.message(intent.action, &intent.resource),
            "workspace_manifest",
        )
        .with_tool(tool);
    }
    if let CapabilityDenial::LivePathProtected(path) = denial {
        return PolicyDenial::new(
            "live_path_protected",
            intent.action.as_str(),
            path.clone(),
            PolicyAlternative::tool("job", "Use Safe deploy (job deploy)."),
            denial.message(intent.action, path),
            "manifest_live_path",
        )
        .with_tool(tool);
    }
    PolicyDenial::new(
        "capability_not_in_profile",
        intent.action.as_str(),
        intent.resource.clone(),
        PolicyAlternative::delegate(
            "organizer",
            "Delegate the task to an organizer or update the mission capability profile.",
        ),
        denial.message(intent.action, &intent.resource),
        "capability_profile",
    )
    .with_tool(tool)
}

/// Whether a shell command contains a builtin-denied shell-search utility in
/// any pipeline segment or nested payload.
pub(crate) fn command_uses_shell_search(resource: &str) -> bool {
    let parsed = escape_tools::capability::parse_shell_command(resource);
    for (index, segment) in parsed.segments.iter().enumerate() {
        let trimmed = segment.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        if segment.piped_from_prev && escape_tools::capability::is_piped_stream_shaper(trimmed) {
            continue;
        }
        if parsed
            .invocations
            .iter()
            .filter(|inv| inv.outer_segment == index)
            .any(|inv| SHELL_SEARCH_BINS.contains(&inv.bin.as_str()))
        {
            return true;
        }
    }
    false
}

fn normalize_tool_name(name: &str) -> &str {
    match name {
        "bash" => "shell",
        "code_map" => "code_intel",
        other => other,
    }
}
