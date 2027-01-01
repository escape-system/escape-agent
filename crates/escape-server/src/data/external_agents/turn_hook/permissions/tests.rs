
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
