//! Permission policy evaluation, auto-mode outcomes, and snapshot assembly.

use serde_json::Value;

use super::super::super::normalize::{extract_command, extract_security_warning};
use super::super::super::protocol::{RequestPermissionOutcome, RequestPermissionParams};
use super::super::types::{AcpSessionPolicy, PendingPermissionSnapshot, PermissionChoiceSnapshot};

pub(super) fn policy_blocks_tool_call(
    policy: &AcpSessionPolicy,
    params: &RequestPermissionParams,
) -> bool {
    if is_our_mcp_request(params) {
        return false;
    }
    if policy.restrict_direct_tools {
        return true;
    }
    if policy.read_only_direct_tools {
        let read_only_kind = matches!(
            params.tool_call.kind.as_deref(),
            Some("read" | "search" | "think" | "fetch")
        );
        return !read_only_kind || is_mutating_or_exec_raw(params);
    }
    false
}

fn is_mutating_or_exec_raw(params: &RequestPermissionParams) -> bool {
    params
        .tool_call
        .raw_input
        .as_ref()
        .and_then(Value::as_object)
        .is_some_and(|raw| {
            [
                "CommandLine",
                "command_line",
                "commandLine",
                "command",
                "TargetFile",
                "target_file",
                "TargetContent",
                "ReplacementContent",
                "CodeMarkdown",
                "CodeChunks",
                "PatchText",
                "patchText",
            ]
            .iter()
            .any(|k| raw.contains_key(*k))
        })
}

pub(super) fn evaluate_mode_auto_outcome(
    mode_id: &str,
    params: &RequestPermissionParams,
) -> Option<RequestPermissionOutcome> {
    let allow = params.allow_option()?;
    let matches_auto = match mode_id {
        "yolo" => true,
        "auto_edit" => params.tool_call.kind.as_deref() == Some("edit"),
        "auto" => is_our_mcp_request(params),
        _ => false,
    };
    matches_auto.then(|| RequestPermissionOutcome::Selected {
        option_id: allow.option_id.clone(),
    })
}

fn is_our_mcp_request(params: &RequestPermissionParams) -> bool {
    let raw = params
        .tool_call
        .raw_input
        .as_ref()
        .and_then(Value::as_object);
    raw.and_then(|o| o.get("ServerName").and_then(Value::as_str))
        .is_some_and(|name| {
            matches!(
                name,
                "escape-agent" | "escape-agent-orchestrator" | "opencode"
            )
        })
}

pub(super) fn build_permission_snapshot(
    req_id: &str,
    params: &RequestPermissionParams,
) -> PendingPermissionSnapshot {
    let command = extract_command(
        params.tool_call.raw_input.as_ref(),
        params.tool_call.raw_output.as_ref(),
    );
    let raw_obj = params
        .tool_call
        .raw_input
        .as_ref()
        .and_then(Value::as_object);
    let mcp_server_name = raw_obj
        .and_then(|obj| obj.get("ServerName").and_then(Value::as_str))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mcp_tool_name = raw_obj
        .and_then(|obj| obj.get("ToolName").and_then(Value::as_str))
        .or(params.tool_call.name.as_deref())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let options = params
        .options
        .iter()
        .map(|opt| PermissionChoiceSnapshot {
            option_id: opt.option_id.clone(),
            name: opt.name.clone(),
            kind: opt.kind.clone(),
            security_warning: extract_security_warning(opt.meta.as_ref()),
        })
        .collect();
    PendingPermissionSnapshot {
        request_id: req_id.to_owned(),
        session_id: params.session_id.clone(),
        tool_call_id: params.tool_call.tool_call_id.clone(),
        title: params.tool_call.title.clone(),
        kind: params.tool_call.kind.clone(),
        command,
        mcp_server_name,
        mcp_tool_name,
        options,
    }
}
