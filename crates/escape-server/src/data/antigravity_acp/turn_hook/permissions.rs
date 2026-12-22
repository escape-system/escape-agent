//! ACP permission policy evaluation and auto-allow/deny decisions.

use escape_antigravity::acp::PendingPermissionSnapshot;
use escape_runtime::capability::acp::{
    AcpPermissionInput, evaluate_acp_capability, parse_profile_block,
};
use escape_runtime::{HarnessTurnRequest, PermissionAsk, PermissionDecision};

fn is_our_mcp_server(perm: &PendingPermissionSnapshot) -> bool {
    perm.mcp_server_name
        .as_deref()
        .is_some_and(|name| matches!(name, "escape-agent" | "escape-agent-orchestrator"))
}

fn is_orchestration_mcp_permission(perm: &PendingPermissionSnapshot) -> bool {
    if !is_our_mcp_server(perm) {
        return false;
    }
    let Some(tool) = perm.mcp_tool_name.as_deref() else {
        return false;
    };
    !escape_runtime::is_complex_root_restricted_tool(tool)
}

fn is_orchestrator_blocked_mcp_permission(perm: &PendingPermissionSnapshot) -> bool {
    if !is_our_mcp_server(perm) {
        return false;
    }
    perm.mcp_tool_name
        .as_deref()
        .is_some_and(escape_runtime::is_orchestrator_blocked_tool)
}

fn title_lower(perm: &PendingPermissionSnapshot) -> String {
    perm.title
        .as_deref()
        .unwrap_or_default()
        .to_ascii_lowercase()
}

fn is_side_effect_mutation_permission(perm: &PendingPermissionSnapshot) -> bool {
    if matches!(perm.kind.as_deref(), Some("edit" | "delete" | "move")) {
        return true;
    }
    if perm
        .mcp_tool_name
        .as_deref()
        .is_some_and(escape_runtime::is_complex_root_restricted_tool)
    {
        return true;
    }
    let title = title_lower(perm);
    [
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
    if matches!(
        perm.kind.as_deref(),
        Some("execute" | "edit" | "delete" | "move")
    ) {
        return true;
    }
    let title = title_lower(perm);
    title.contains("run_command")
        || title.contains("replace_file_content")
        || title.contains("multi_replace_file_content")
        || title.contains("write_to_file")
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
        "blocked ACP permission request by mission capability profile"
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
        return Some("blocked direct shell/edit ACP tool call on organizer coordinator");
    }
    if canonical == "foreman" && is_side_effect_mutation_permission(perm) {
        return Some("blocked direct file mutation ACP tool call on foreman coordinator");
    }
    None
}

pub(super) async fn decide_acp_permission(
    req: &HarnessTurnRequest,
    perm: &PendingPermissionSnapshot,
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
            "blocked side-effecting direct mutation ACP tool call under Complex Mode root policy"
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
            "blocked direct execution ACP tool call under pure orchestrator root policy"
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
    let action = if orchestration_mcp {
        escape_runtime::tool_action(&tool_label).to_owned()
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

#[cfg(test)]
mod tests {
    use super::*;
    use escape_antigravity::acp::{PendingPermissionSnapshot, PermissionChoiceSnapshot};

    fn snapshot(
        kind: Option<&str>,
        title: Option<&str>,
        server: Option<&str>,
        tool: Option<&str>,
    ) -> PendingPermissionSnapshot {
        PendingPermissionSnapshot {
            request_id: "perm_1".to_owned(),
            session_id: "ses_test".to_owned(),
            tool_call_id: "tc_1".to_owned(),
            title: title.map(str::to_owned),
            kind: kind.map(str::to_owned),
            command: Some("command".to_owned()),
            mcp_server_name: server.map(str::to_owned),
            mcp_tool_name: tool.map(str::to_owned),
            options: vec![
                PermissionChoiceSnapshot {
                    option_id: "allow_once".to_owned(),
                    name: "Allow".to_owned(),
                    kind: "allow_once".to_owned(),
                    security_warning: None,
                },
                PermissionChoiceSnapshot {
                    option_id: "reject_once".to_owned(),
                    name: "Reject".to_owned(),
                    kind: "reject_once".to_owned(),
                    security_warning: None,
                },
            ],
        }
    }

    #[test]
    fn complex_root_blocks_only_mutation_tools_and_allows_core_mcp_and_native_exec() {
        let mcp_read = snapshot(
            Some("other"),
            Some("Call read"),
            Some("escape-agent"),
            Some("read"),
        );
        let mcp_shell = snapshot(
            Some("other"),
            Some("Call shell"),
            Some("escape-agent"),
            Some("shell"),
        );
        let mcp_subagent = snapshot(
            Some("other"),
            Some("Call subagent"),
            Some("escape-agent"),
            Some("subagent"),
        );
        let mcp_write = snapshot(
            Some("other"),
            Some("Call write"),
            Some("escape-agent"),
            Some("write"),
        );
        let mcp_symbol = snapshot(
            Some("other"),
            Some("Call symbol_edit"),
            Some("escape-agent"),
            Some("symbol_edit"),
        );
        let native_read = snapshot(Some("read"), Some("Read file"), None, Some("read_file"));
        let native_exec = snapshot(Some("execute"), Some("Run shell command"), None, None);
        let native_edit = snapshot(
            Some("edit"),
            Some("Replace file content"),
            None,
            Some("replace_file_content"),
        );
        let native_write = snapshot(Some("other"), Some("Write to file"), None, None);

        assert!(!complex_root_blocks_permission(true, &mcp_read));
        assert!(!complex_root_blocks_permission(true, &mcp_shell));
        assert!(!complex_root_blocks_permission(true, &mcp_subagent));
        assert!(!complex_root_blocks_permission(true, &native_read));
        assert!(!complex_root_blocks_permission(true, &native_exec));
        assert!(complex_root_blocks_permission(true, &mcp_write));
        assert!(complex_root_blocks_permission(true, &mcp_symbol));
        assert!(complex_root_blocks_permission(true, &native_edit));
        assert!(complex_root_blocks_permission(true, &native_write));
        // Without Complex root restriction nothing is blocked here.
        assert!(!complex_root_blocks_permission(false, &mcp_write));
        assert!(!complex_root_blocks_permission(false, &native_edit));
        // Organizer permission allowlist still treats core MCP tools as allowed.
        assert!(is_orchestration_mcp_permission(&mcp_read));
        assert!(is_orchestration_mcp_permission(&mcp_shell));
        assert!(!is_orchestration_mcp_permission(&mcp_write));
    }

    #[test]
    fn capability_profile_marker_blocks_network_and_mutation_in_acp_hook() {
        let block = "[Mission Capability Profile]\nEffective mission capability profile (server-enforced by the capability PDP):\nJSON: {\"profile\":{\"version\":1,\"grants\":[{\"action\":\"fs.read\"}]},\"primary\":false}";
        let (profile, primary) = parse_profile_block(Some(block)).expect("profile block parses");
        assert!(!primary);
        let write = AcpPermissionInput {
            directory: "/repo",
            is_orchestration_mcp: true,
            mcp_tool_name: Some("write"),
            kind: Some("other"),
            title: Some("Call write"),
            command: None,
        };
        let denial = evaluate_acp_capability(&profile, primary, &write).expect("write denied");
        assert_eq!(denial.reason_code, "capability_not_in_profile");
        assert_eq!(denial.source, "capability_profile");
        assert_eq!(denial.action, "fs.write");
        assert_eq!(denial.alternative.kind, "delegate");
        assert_eq!(denial.alternative.agent.as_deref(), Some("organizer"));

        let network = AcpPermissionInput {
            directory: "/repo",
            is_orchestration_mcp: false,
            mcp_tool_name: None,
            kind: Some("execute"),
            title: Some("run_command"),
            command: Some("curl https://example.invalid"),
        };
        let denial = evaluate_acp_capability(&profile, primary, &network).expect("curl denied");
        assert_eq!(denial.reason_code, "capability_not_in_profile");
        assert_eq!(denial.action, "network");

        let read = AcpPermissionInput {
            directory: "/repo",
            is_orchestration_mcp: true,
            mcp_tool_name: Some("read"),
            kind: Some("other"),
            title: Some("Call read"),
            command: None,
        };
        assert!(evaluate_acp_capability(&profile, primary, &read).is_none());
        assert!(parse_profile_block(None).is_none());
    }
}
