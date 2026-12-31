//! Unified external-agent permission policy evaluation using `CanonicalToolKind`
//! and single-source-of-truth MCP bridge identifiers.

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

#[cfg(test)]
mod tests {
    use std::sync::Arc;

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

    struct RecordingHandler {
        asks: Arc<std::sync::Mutex<Vec<PermissionAsk>>>,
        allow: bool,
    }

    impl escape_runtime::PermissionHandler for RecordingHandler {
        fn resolve(
            &self,
            request: PermissionAsk,
        ) -> futures_util::future::BoxFuture<'static, PermissionDecision> {
            self.asks.lock().expect("asks").push(request);
            let allow = self.allow;
            Box::pin(async move {
                if allow {
                    PermissionDecision::Allow
                } else {
                    PermissionDecision::Deny {
                        message: "denied by test".to_owned(),
                    }
                }
            })
        }
    }

    fn test_request(permissions: Arc<dyn escape_runtime::PermissionHandler>) -> HarnessTurnRequest {
        let resolved = escape_llm::ResolvedModel {
            model: escape_llm::ModelInfo::default_for("test", "alpha"),
            provider: escape_llm::ProviderInfo {
                id: "test".to_owned(),
                canonical: None,
                name: "Test".to_owned(),
                activation: escape_llm::Activation::Auto,
                package: String::new(),
                compatibility: None,
                settings: None,
                headers: None,
                body: None,
                env: Vec::new(),
            },
            variant: None,
            protocol: escape_llm::Protocol::OpenAiChat,
            base_url: "http://unused.invalid".to_owned(),
            reference: "test/alpha".to_owned(),
        };
        HarnessTurnRequest {
            session_id: "ses_test".to_owned(),
            assistant_message_id: "msg_test".to_owned(),
            directory: "/repo".to_owned(),
            agent_id: "engineer".to_owned(),
            model: escape_types::ModelRef {
                provider_id: "test".to_owned(),
                id: "alpha".to_owned(),
                variant: None,
                credential_id: None,
            },
            resolved_model: resolved,
            prompt_text: String::new(),
            attachments: Vec::new(),
            transcript_summary: None,
            system_append: None,
            acp_session_id: None,
            permissions,
            permission_auto_allow: false,
            orchestration_auto_allow: false,
            flags: escape_config::SessionFlags::default(),
            restricts_root_tools: false,
            root_tools_mode: escape_config::RootToolsMode::Full,
            policy_signature: "test".to_owned(),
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
        assert!(!complex_root_blocks_permission(false, &mcp_write));
        assert!(!complex_root_blocks_permission(false, &native_edit));
        assert!(!is_orchestration_mcp_permission(&mcp_read));
        assert!(!is_orchestration_mcp_permission(&mcp_shell));
        assert!(!is_orchestration_mcp_permission(&mcp_write));
        assert!(is_orchestration_mcp_permission(&mcp_subagent));
    }

    #[tokio::test]
    async fn bridge_attached_defers_mcp_tools_and_canonicalizes_native_actions() {
        let asks = Arc::new(std::sync::Mutex::new(Vec::new()));
        let req = test_request(Arc::new(RecordingHandler {
            asks: Arc::clone(&asks),
            allow: false,
        }));
        let mcp_read = snapshot(
            Some("other"),
            Some("Call read"),
            Some("escape-agent"),
            Some("read"),
        );
        assert_eq!(
            decide_driver_permission(&req, &mcp_read, true)
                .await
                .as_deref(),
            Some("allow_once")
        );
        assert!(asks.lock().expect("asks").is_empty());

        let native_exec = snapshot(Some("execute"), Some("Run shell command"), None, None);
        assert_eq!(
            decide_driver_permission(&req, &native_exec, true)
                .await
                .as_deref(),
            Some("reject_once")
        );
        let recorded = asks.lock().expect("asks").clone();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].action, "shell");
    }

    #[tokio::test]
    async fn non_command_fallback_populates_resources() {
        let asks = Arc::new(std::sync::Mutex::new(Vec::new()));
        let req = test_request(Arc::new(RecordingHandler {
            asks: Arc::clone(&asks),
            allow: false,
        }));
        let mut native_read = snapshot(
            Some("read"),
            Some("Read /repo/a.rs"),
            None,
            Some("view_file"),
        );
        native_read.command = None;
        assert_eq!(
            decide_driver_permission(&req, &native_read, false)
                .await
                .as_deref(),
            Some("reject_once")
        );
        let recorded = asks.lock().expect("asks").clone();
        assert_eq!(recorded[0].resources, vec!["Read /repo/a.rs"]);
    }
}
