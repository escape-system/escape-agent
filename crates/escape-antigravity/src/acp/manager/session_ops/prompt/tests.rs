
#[cfg(test)]
mod tests {
    use super::*;
    use crate::acp::manager::AntigravityAcpConfig;
    use crate::acp::manager::handler::PendingPermissionKind;
    use crate::acp::manager::types::PendingPermissionSnapshot;
    use crate::acp::protocol::{
        PermissionOption, RequestPermissionOutcome, RequestPermissionParams, ToolCallUpdate,
    };
    use tokio::sync::oneshot;

    fn sample_params(session_id: &str) -> RequestPermissionParams {
        RequestPermissionParams {
            session_id: session_id.to_owned(),
            tool_call: ToolCallUpdate {
                tool_call_id: "tc_1".to_owned(),
                title: Some("Run".to_owned()),
                name: None,
                kind: Some("execute".to_owned()),
                status: None,
                content: None,
                locations: None,
                raw_input: None,
                raw_output: None,
                meta: None,
            },
            options: vec![PermissionOption {
                option_id: "allow".to_owned(),
                name: "Allow".to_owned(),
                kind: "allow_once".to_owned(),
                meta: None,
            }],
            meta: None,
        }
    }

    #[tokio::test]
    async fn active_turn_guard_drop_cancels_pending_permissions_for_session_only() {
        let dir = tempfile::tempdir().expect("tempdir");
        let manager =
            AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
        let mut events = manager.subscribe();

        let (tx_drop, rx_drop) = oneshot::channel();
        let (tx_keep, _rx_keep) = oneshot::channel();
        {
            let mut perms = manager.shared.pending_permissions.lock().await;
            perms.insert(
                "perm_drop".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_drop"),
                    tx: tx_drop,
                },
            );
            perms.insert(
                "perm_keep".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_keep"),
                    tx: tx_keep,
                },
            );
        }
        {
            let mut snaps = manager.shared.pending_permission_snapshots.lock().await;
            for (id, sid) in [("perm_drop", "ses_drop"), ("perm_keep", "ses_keep")] {
                snaps.insert(
                    id.to_owned(),
                    PendingPermissionSnapshot {
                        request_id: id.to_owned(),
                        session_id: sid.to_owned(),
                        tool_call_id: "tc_1".to_owned(),
                        title: None,
                        kind: None,
                        command: None,
                        mcp_server_name: None,
                        mcp_tool_name: None,
                        options: Vec::new(),
                    },
                );
            }
        }

        manager.shared.enter_active_turn("ses_prev");
        manager.shared.enter_active_turn("ses_drop");
        {
            let _guard = ActiveTurnGuard {
                shared: &manager.shared,
                session_id: "ses_drop".to_owned(),
                clear_pending_on_drop: true,
            };
        }

        assert_eq!(
            manager.shared.unique_active_turn_session(),
            crate::acp::manager::handler::ActiveTurnLookup::Unique("ses_prev".to_owned())
        );
        assert_eq!(
            rx_drop.await.expect("cancelled"),
            RequestPermissionOutcome::Cancelled
        );
        assert!(
            !manager
                .shared
                .pending_permissions
                .lock()
                .await
                .contains_key("perm_drop")
        );
        assert!(
            manager
                .shared
                .pending_permissions
                .lock()
                .await
                .contains_key("perm_keep")
        );
        assert!(
            !manager
                .shared
                .pending_permission_snapshots
                .lock()
                .await
                .contains_key("perm_drop")
        );
        assert!(
            manager
                .shared
                .pending_permission_snapshots
                .lock()
                .await
                .contains_key("perm_keep")
        );
        match events.recv().await.expect("permission resolved") {
            AcpManagerEvent::PermissionResolved { request_id } => {
                assert_eq!(request_id, "perm_drop");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[allow(clippy::too_many_lines)]
    #[tokio::test]
    async fn overlapping_turns_track_sessions_independently_and_scope_elicitations() {
        use crate::acp::client::AcpClientHandler;
        use crate::acp::manager::handler::{
            ActiveTurnLookup, ManagerClientHandler, PendingQuestionKind, SessionEntry,
        };
        use crate::acp::manager::types::{AcpSessionPolicy, PendingQuestionSnapshot};
        use crate::acp::normalize::extract_elicitation_form;

        let dir = tempfile::tempdir().expect("tempdir");
        let ws_a = dir.path().join("ws_a");
        let ws_b = dir.path().join("ws_b");
        std::fs::create_dir_all(&ws_a).expect("ws_a");
        std::fs::create_dir_all(&ws_b).expect("ws_b");
        std::fs::write(ws_a.join("a.txt"), "alpha\n").expect("a.txt");
        std::fs::write(ws_b.join("b.txt"), "beta\n").expect("b.txt");

        let mut cfg = AntigravityAcpConfig::new(dir.path().to_path_buf());
        cfg.serialize_prompts = false;
        let manager = AntigravityAcpManager::new(cfg);
        {
            let mut sessions = manager.shared.sessions.write().await;
            sessions.insert(
                "ses_a".to_owned(),
                SessionEntry {
                    cwd: ws_a.clone(),
                    mode_id: "default".to_owned(),
                    system_prompt_append: None,
                    config_options: Vec::new(),
                    broken: false,
                    policy: AcpSessionPolicy::default(),
                    system_prompt_appended: false,
                    attached_mcp_servers: std::collections::BTreeSet::new(),
                },
            );
            sessions.insert(
                "ses_b".to_owned(),
                SessionEntry {
                    cwd: ws_b.clone(),
                    mode_id: "default".to_owned(),
                    system_prompt_append: None,
                    config_options: Vec::new(),
                    broken: false,
                    policy: AcpSessionPolicy::default(),
                    system_prompt_appended: false,
                    attached_mcp_servers: std::collections::BTreeSet::new(),
                },
            );
        }

        // Park one permission per session and one unowned (session_id: None) elicitation.
        let (tx_a, rx_a) = oneshot::channel();
        let (tx_b, mut rx_b) = oneshot::channel();
        let (tx_elicit, rx_elicit) = oneshot::channel();
        {
            let mut perms = manager.shared.pending_permissions.lock().await;
            perms.insert(
                "perm_a".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_a"),
                    tx: tx_a,
                },
            );
            perms.insert(
                "perm_b".to_owned(),
                PendingPermissionKind::Approval {
                    params: sample_params("ses_b"),
                    tx: tx_b,
                },
            );
        }
        {
            let mut snaps = manager.shared.pending_permission_snapshots.lock().await;
            for (id, sid) in [("perm_a", "ses_a"), ("perm_b", "ses_b")] {
                snaps.insert(
                    id.to_owned(),
                    PendingPermissionSnapshot {
                        request_id: id.to_owned(),
                        session_id: sid.to_owned(),
                        tool_call_id: "tc_1".to_owned(),
                        title: None,
                        kind: None,
                        command: None,
                        mcp_server_name: None,
                        mcp_tool_name: None,
                        options: Vec::new(),
                    },
                );
            }
        }
        let sample_form = extract_elicitation_form(Some(&serde_json::json!({
            "type": "object",
            "properties": {
                "q1": { "type": "string", "title": "Target env?", "enum": ["dev", "prod"] }
            }
        })))
        .expect("sample elicitation form");
        {
            manager.shared.pending_questions.lock().await.insert(
                "ques_unowned".to_owned(),
                PendingQuestionKind::Elicitation {
                    session_id: None,
                    form: sample_form,
                    tx: tx_elicit,
                },
            );
            manager
                .shared
                .pending_question_snapshots
                .lock()
                .await
                .insert(
                    "ques_unowned".to_owned(),
                    PendingQuestionSnapshot {
                        request_id: "ques_unowned".to_owned(),
                        session_id: None,
                        questions: Vec::new(),
                        message: None,
                    },
                );
        }

        let handler = ManagerClientHandler {
            shared: Arc::clone(&manager.shared),
        };
        manager.shared.enter_active_turn("ses_a");
        let guard_a = ActiveTurnGuard {
            shared: &manager.shared,
            session_id: "ses_a".to_owned(),
            clear_pending_on_drop: true,
        };
        manager.shared.enter_active_turn("ses_b");
        let guard_b = ActiveTurnGuard {
            shared: &manager.shared,
            session_id: "ses_b".to_owned(),
            clear_pending_on_drop: true,
        };

        assert_eq!(
            manager.shared.unique_active_turn_session(),
            ActiveTurnLookup::Ambiguous
        );
        // Unscoped read fails closed when two turns overlap.
        assert!(
            handler
                .read_text_file(ws_a.join("a.txt").to_str().expect("utf8"), None, None)
                .await
                .is_err()
        );
        // Session-scoped read stays confined to the named session's root.
        assert_eq!(
            handler
                .read_text_file_for_session(
                    Some("ses_a"),
                    ws_a.join("a.txt").to_str().expect("utf8"),
                    None,
                    None,
                )
                .await
                .expect("read a"),
            "alpha"
        );
        assert!(
            handler
                .read_text_file_for_session(
                    Some("ses_a"),
                    ws_b.join("b.txt").to_str().expect("utf8"),
                    None,
                    None,
                )
                .await
                .is_err()
        );

        // Removing ses_a's permission leaves only the unowned elicitation; neither session may pause on it.
        assert_eq!(manager.shared.clear_pending_for_session("ses_a").await, 1);
        assert!(!manager.shared.has_pending_for_session("ses_a").await);
        assert!(manager.shared.has_pending_for_session("ses_b").await);
        assert!(
            manager
                .shared
                .pending_questions
                .lock()
                .await
                .contains_key("ques_unowned")
        );

        // Dropping turn A leaves turn B active and does not disturb ses_b or unowned elicitation.
        drop(guard_a);
        assert_eq!(
            rx_a.await.expect("perm_a cancelled"),
            RequestPermissionOutcome::Cancelled
        );
        assert_eq!(
            manager.shared.unique_active_turn_session(),
            ActiveTurnLookup::Unique("ses_b".to_owned())
        );
        assert!(rx_b.try_recv().is_err());
        assert!(
            manager
                .shared
                .pending_questions
                .lock()
                .await
                .contains_key("ques_unowned")
        );

        // Dropping the last active turn (B) clears ses_b and orphaned unowned elicitation.
        drop(guard_b);
        assert_eq!(
            manager.shared.unique_active_turn_session(),
            ActiveTurnLookup::None
        );
        assert_eq!(
            rx_b.await.expect("perm_b cancelled"),
            RequestPermissionOutcome::Cancelled
        );
        assert_eq!(
            rx_elicit.await.expect("elicit cancelled"),
            serde_json::json!({ "action": "cancel" })
        );
        assert!(manager.shared.pending_questions.lock().await.is_empty());
        assert!(
            manager
                .shared
                .pending_question_snapshots
                .lock()
                .await
                .is_empty()
        );
    }

    #[tokio::test]
    async fn pending_permissions_and_reemit_pending_recover_by_session() {
        use crate::acp::manager::types::PendingQuestionSnapshot;

        let dir = tempfile::tempdir().expect("tempdir");
        let manager =
            AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));

        {
            let mut snaps = manager.shared.pending_permission_snapshots.lock().await;
            for (id, sid) in [("perm_a", "ses_a"), ("perm_b", "ses_b")] {
                snaps.insert(
                    id.to_owned(),
                    PendingPermissionSnapshot {
                        request_id: id.to_owned(),
                        session_id: sid.to_owned(),
                        tool_call_id: "tc_1".to_owned(),
                        title: None,
                        kind: None,
                        command: None,
                        mcp_server_name: None,
                        mcp_tool_name: None,
                        options: Vec::new(),
                    },
                );
            }
        }
        {
            manager
                .shared
                .pending_question_snapshots
                .lock()
                .await
                .insert(
                    "ques_a".to_owned(),
                    PendingQuestionSnapshot {
                        request_id: "ques_a".to_owned(),
                        session_id: Some("ses_a".to_owned()),
                        questions: Vec::new(),
                        message: None,
                    },
                );
        }

        let perms_a = manager.pending_permissions("ses_a").await;
        assert_eq!(perms_a.len(), 1);
        assert_eq!(perms_a[0].request_id, "perm_a");
        let ques_a = manager.pending_questions("ses_a").await;
        assert_eq!(ques_a.len(), 1);
        assert_eq!(ques_a[0].request_id, "ques_a");
        assert!(manager.pending_questions("ses_b").await.is_empty());

        // Fresh subscriber simulates catching up after RecvError::Lagged dropped earlier events.
        let mut rx = manager.subscribe();
        assert_eq!(manager.reemit_pending(Some("ses_a")).await, 2);
        let mut saw = Vec::new();
        for _ in 0..2 {
            match rx.recv().await.expect("reemitted event") {
                AcpManagerEvent::PermissionRequested { request } => {
                    saw.push(request.request_id);
                }
                AcpManagerEvent::QuestionRequested { request } => {
                    saw.push(request.request_id);
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        saw.sort();
        assert_eq!(saw, vec!["perm_a", "ques_a"]);
        assert!(rx.try_recv().is_err());
        assert_eq!(manager.reemit_pending(None).await, 3);
    }
}
