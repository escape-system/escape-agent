use escape_antigravity::acp::PendingPermissionSnapshot;
use escape_runtime::capability::acp::{
    AcpPermissionInput, evaluate_acp_capability, parse_profile_block,
};
use escape_runtime::{HarnessTurnRequest, PermissionAsk, PermissionDecision};
use escape_types::{CanonicalToolKind, is_escape_mcp_server_name};

fn is_our_mcp_server(perm: &PendingPermissionSnapshot) -> bool {
    perm.mcp_server_name
        .as_deref()
        .is_some_and(is_escape_mcp_server_name)
}

fn is_orchestration_mcp_permission(perm: &PendingPermissionSnapshot) -> bool {
    if !is_our_mcp_server(perm) {
        return false;
    }
    perm.mcp_tool_name
        .as_deref()
        .is_some_and(escape_runtime::is_orchestration_mcp_tool)
}

fn is_orchestrator_blocked_mcp_permission(perm: &PendingPermissionSnapshot) -> bool {
    if !is_our_mcp_server(perm) {
        return false;
    }
    perm.mcp_tool_name
        .as_deref()
        .is_some_and(escape_runtime::is_orchestrator_blocked_tool)
}

fn classify_permission_tool(perm: &PendingPermissionSnapshot) -> CanonicalToolKind {
    let by_name = CanonicalToolKind::classify(perm.mcp_tool_name.as_deref(), perm.kind.as_deref());
    if by_name != CanonicalToolKind::Other {
        return by_name;
    }
    let title = perm
        .title
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase();
    if [
        "replace_file_content",
        "multi_replace_file_content",
        "write_to_file",
        "edit_file",
        "create_file",
        "delete_file",
        "move_file",
        "write file",
        "write to file",
        "create file",
        "replace file",
        "replace file content",
        "edit file",
        "delete file",
        "move file",
    ]
    .iter()
    .any(|needle| title.contains(needle))
    {
        return CanonicalToolKind::Edit;
    }
    if title.contains("run_command")
        || title.contains("run shell")
        || title.contains("execute command")
    {
        return CanonicalToolKind::Shell;
    }
    CanonicalToolKind::Other
}

fn is_side_effect_mutation_permission(perm: &PendingPermissionSnapshot) -> bool {
    if perm
        .mcp_tool_name
        .as_deref()
        .is_some_and(escape_runtime::is_complex_root_restricted_tool)
    {
        return true;
    }
    classify_permission_tool(perm).is_mutating()
}

/// Complex Level >= 2 restricts only side-effecting mutation tools; core
/// read/search/shell/verify/coordinate tools are never blocked as restricted.
pub(super) fn complex_root_blocks_permission(
    restricts_root_tools: bool,
    perm: &PendingPermissionSnapshot,
) -> bool {
    restricts_root_tools && is_side_effect_mutation_permission(perm)
}

fn is_coordinator_blocked_permission(perm: &PendingPermissionSnapshot) -> bool {
    let kind = classify_permission_tool(perm);
    kind.is_mutating() || kind.is_exec()
}

fn capability_profile_blocks(req: &HarnessTurnRequest, perm: &PendingPermissionSnapshot) -> bool {
    let Some((profile, primary)) = parse_profile_block(req.system_append.as_deref()) else {
        return false;
    };
    let input = AcpPermissionInput {
        directory: &req.directory,
        is_orchestration_mcp: is_our_mcp_server(perm),
        mcp_tool_name: perm.mcp_tool_name.as_deref(),
        kind: perm.kind.as_deref(),
        title: perm.title.as_deref(),
        command: perm.command.as_deref(),
    };
    let Some(denial) = evaluate_acp_capability(&profile, primary, &input) else {
        return false;
    };
    tracing::info!(
        session_id = %req.session_id,
        agent_id = %req.agent_id,
        tool = %denial.tool.as_deref().unwrap_or("acp"),
        action = %denial.action,
        resource = %denial.resource,
        reason_code = %denial.reason_code,
        alternative = %denial.alternative.description,
        source = %denial.source,
        "blocked external agent permission request by mission capability profile"
    );
    true
}

fn coordinator_blocks_permission(
    agent_id: &str,
    orchestration_mcp: bool,
    perm: &PendingPermissionSnapshot,
) -> Option<&'static str> {
    if orchestration_mcp {
        return None;
    }
    let canonical = escape_config::normalize_agent_id(agent_id);
    if canonical == "organizer" && is_coordinator_blocked_permission(perm) {
        return Some("blocked direct shell/edit tool call on organizer coordinator");
    }
    if canonical == "foreman" && is_side_effect_mutation_permission(perm) {
        return Some("blocked direct file mutation tool call on foreman coordinator");
    }
    None
}

pub(super) async fn decide_driver_permission(
    req: &HarnessTurnRequest,
    perm: &PendingPermissionSnapshot,
    bridge_attached: bool,
) -> Option<String> {
    let allow_opt = perm
        .options
        .iter()
        .find(|o| o.kind == "allow_once")
        .or_else(|| perm.options.iter().find(|o| o.kind == "allow_always"))
        .map(|o| o.option_id.clone());
    let reject_opt = perm
        .options
        .iter()
        .find(|o| matches!(o.kind.as_str(), "reject_once" | "reject_always"))
        .map(|o| o.option_id.clone());

    if is_our_mcp_server(perm) && bridge_attached {
        return allow_opt;
    }

    let orchestration_mcp = is_orchestration_mcp_permission(perm);
    if capability_profile_blocks(req, perm) {
        return reject_opt;
    }
    if complex_root_blocks_permission(req.restricts_root_tools, perm) {
        let tool = perm
            .mcp_tool_name
            .as_deref()
            .or(perm.kind.as_deref())
            .unwrap_or("acp");
        let resource = perm
            .command
            .as_deref()
            .or(perm.title.as_deref())
            .unwrap_or("*");
        tracing::info!(
            session_id = %req.session_id,
            agent_id = %req.agent_id,
            tool = %tool,
            action = "fs.write",
            resource = %resource,
            reason_code = "complex_side_effect_denied",
            alternative = "delegate organizer",
            "blocked side-effecting direct mutation tool call under Complex Mode root policy"
        );
        return reject_opt;
    }
    if req.root_tools_mode == escape_config::RootToolsMode::Orchestrator
        && (is_orchestrator_blocked_mcp_permission(perm) || !orchestration_mcp)
    {
        let tool = perm
            .mcp_tool_name
            .as_deref()
            .or(perm.kind.as_deref())
            .unwrap_or("acp");
        tracing::info!(
            session_id = %req.session_id,
            agent_id = %req.agent_id,
            tool = %tool,
            reason_code = "complex_orchestrator_tool_denied",
            "blocked direct execution tool call under pure orchestrator root policy"
        );
        return reject_opt;
    }
    if let Some(reason) = coordinator_blocks_permission(&req.agent_id, orchestration_mcp, perm) {
        tracing::info!(
            session_id = %req.session_id,
            agent_id = %req.agent_id,
            kind = ?perm.kind,
            title = ?perm.title,
            "{reason}"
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
    let action = if is_our_mcp_server(perm) {
        escape_runtime::tool_action(&tool_label).to_owned()
    } else {
        classify_permission_tool(perm)
            .canonical_name()
            .map(str::to_owned)
            .or_else(|| perm.kind.clone())
            .unwrap_or_else(|| "acp".to_owned())
    };
    let resources: Vec<String> = perm
        .command
        .clone()
        .or_else(|| perm.title.clone())
        .into_iter()
        .filter(|value| !value.trim().is_empty())
        .collect();
    let resources = if resources.is_empty() {
        vec![tool_label.clone()]
    } else {
        resources
    };
    let decision = req
        .permissions
        .resolve(PermissionAsk {
            session_id: req.session_id.clone(),
            message_id: req.assistant_message_id.clone(),
            tool_call_id: perm.tool_call_id.clone(),
            tool: tool_label,
            action,
            resources,
            message: perm.title.clone(),
        })
        .await;
    match decision {
        PermissionDecision::Allow => allow_opt,
        PermissionDecision::Deny { .. } => reject_opt,
    }
}
