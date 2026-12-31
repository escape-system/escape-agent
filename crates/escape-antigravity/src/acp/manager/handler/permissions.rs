//! Permission policy evaluation, auto-mode outcomes, and snapshot assembly.

use std::collections::BTreeSet;

use serde_json::Value;

use super::super::super::normalize::{extract_command, extract_security_warning};
use super::super::super::protocol::{RequestPermissionOutcome, RequestPermissionParams};
use super::super::super::tool_names::{is_mutating_tool_call, is_read_only_tool_call};
use super::super::types::{AcpSessionPolicy, PendingPermissionSnapshot, PermissionChoiceSnapshot};

pub(in super::super) fn policy_blocks_tool_call(
    policy: &AcpSessionPolicy,
    params: &RequestPermissionParams,
    attached_mcp_servers: &BTreeSet<String>,
) -> bool {
    if is_our_mcp_request(params, attached_mcp_servers) {
        return false;
    }
    if policy.restrict_direct_tools {
        return true;
    }
    if policy.read_only_direct_tools {
        return !is_read_only_tool_call(
            params.tool_call.name.as_deref(),
            params.tool_call.kind.as_deref(),
            params.tool_call.raw_input.as_ref(),
        );
    }
    false
}

pub(in super::super) fn evaluate_mode_auto_outcome(
    mode_id: &str,
    params: &RequestPermissionParams,
    attached_mcp_servers: &BTreeSet<String>,
) -> Option<RequestPermissionOutcome> {
    let allow = params.allow_option()?;
    let matches_auto = match mode_id {
        "yolo" => true,
        "auto_edit" => is_mutating_tool_call(
            params.tool_call.name.as_deref(),
            params.tool_call.kind.as_deref(),
        ),
        "auto" => is_our_mcp_request(params, attached_mcp_servers),
        _ => false,
    };
    matches_auto.then(|| RequestPermissionOutcome::Selected {
        option_id: allow.option_id.clone(),
    })
}

/// Returns `true` only when `rawInput.ServerName` matches a canonical Escape
/// Agent MCP bridge name that was actually injected into this session.
///
/// Trust boundary: ACP permission requests do not cryptographically attest the
/// backing MCP server, so verifying session attachment blocks spoofing when no
/// bridge (or a different bridge variant) was attached.
fn is_our_mcp_request(
    params: &RequestPermissionParams,
    attached_mcp_servers: &BTreeSet<String>,
) -> bool {
    let raw = params
        .tool_call
        .raw_input
        .as_ref()
        .and_then(Value::as_object);
    raw.and_then(|o| o.get("ServerName").and_then(Value::as_str))
        .is_some_and(|name| {
            escape_types::is_escape_mcp_server_name(name) && attached_mcp_servers.contains(name)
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
