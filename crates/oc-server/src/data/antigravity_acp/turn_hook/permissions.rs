//! ACP permission policy evaluation and auto-allow/deny decisions.

use oc_antigravity::acp::PendingPermissionSnapshot;
use oc_runtime::{HarnessTurnRequest, PermissionAsk, PermissionDecision};

fn is_orchestration_mcp_permission(perm: &PendingPermissionSnapshot) -> bool {
    let is_our_server = perm.mcp_server_name.as_deref().is_some_and(|name| {
        matches!(
            name,
            "escape-agent" | "escape-agent-orchestrator" | "opencode"
        )
    });
    if !is_our_server {
        return false;
    }
    let Some(tool) = perm.mcp_tool_name.as_deref() else {
        return false;
    };
    !oc_runtime::is_complex_root_restricted_tool(tool)
}

fn is_coordinator_blocked_permission(perm: &PendingPermissionSnapshot) -> bool {
    if matches!(
        perm.kind.as_deref(),
        Some("execute" | "edit" | "delete" | "move")
    ) {
        return true;
    }
    let title_lower = perm
        .title
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    title_lower.contains("run_command")
        || title_lower.contains("replace_file_content")
        || title_lower.contains("multi_replace_file_content")
        || title_lower.contains("write_to_file")
}

pub(super) async fn decide_acp_permission(
    req: &HarnessTurnRequest,
    perm: &PendingPermissionSnapshot,
) -> Option<String> {
    let allow_opt = perm
        .options
        .iter()
        .find(|o| matches!(o.kind.as_str(), "allow_once" | "allow_always"))
        .map(|o| o.option_id.clone());
    let reject_opt = perm
        .options
        .iter()
        .find(|o| matches!(o.kind.as_str(), "reject_once" | "reject_always"))
        .map(|o| o.option_id.clone());

    let orchestration_mcp = is_orchestration_mcp_permission(perm);
    if req.restricts_root_tools && !orchestration_mcp {
        tracing::info!(
            session_id = %req.session_id,
            agent_id = %req.agent_id,
            kind = ?perm.kind,
            title = ?perm.title,
            "blocked native/direct ACP tool call under Complex Mode root delegation policy"
        );
        return reject_opt;
    }
    if req.agent_id == "organizer" && !orchestration_mcp && is_coordinator_blocked_permission(perm)
    {
        tracing::info!(
            session_id = %req.session_id,
            kind = ?perm.kind,
            title = ?perm.title,
            "blocked direct shell/edit ACP tool call on organizer coordinator"
        );
        return reject_opt;
    }

    if orchestration_mcp && req.orchestration_auto_allow {
        return allow_opt;
    }
    if !orchestration_mcp && req.permission_auto_allow {
        return allow_opt;
    }

    let tool_label = perm
        .mcp_tool_name
        .as_deref()
        .or(perm.kind.as_deref())
        .unwrap_or("acp")
        .to_owned();
    let action = if orchestration_mcp {
        oc_runtime::tool_action(&tool_label).to_owned()
    } else {
        perm.kind.clone().unwrap_or_else(|| "acp".to_owned())
    };
    let decision = req
        .permissions
        .resolve(PermissionAsk {
            session_id: req.session_id.clone(),
            message_id: req.assistant_message_id.clone(),
            tool_call_id: perm.tool_call_id.clone(),
            tool: tool_label,
            action,
            resources: perm.command.clone().into_iter().collect(),
            message: perm.title.clone(),
        })
        .await;
    match decision {
        PermissionDecision::Allow => allow_opt,
        PermissionDecision::Deny { .. } => reject_opt,
    }
}
