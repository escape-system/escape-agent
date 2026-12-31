use super::super::super::outcome::epoch_ms_to_rfc3339;
use super::super::types::AntigravityAcpConfig;
use super::*;

#[tokio::test]
async fn switch_profile_resets_auth_secrets_and_rotation_uses_reset_at_and_validation() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));

    manager
        .add_profile(
            "work",
            Some("Work"),
            Some(AntigravityAuthMethod::GeminiApiKey),
        )
        .expect("create secondary profile");

    manager
        .configure_auth(
            AntigravityAuthConfig {
                auth_method: AntigravityAuthMethod::OAuthBusiness,
                gcp_project: "proj-1".to_owned(),
                gcp_location: "us-central1".to_owned(),
                ..AntigravityAuthConfig::default()
            }
            .with_api_key("secret-key-default"),
        )
        .await
        .expect("configure auth");

    // Prepare valid token on secondary profile so rotation can target it.
    let work_profile = AntigravityProfile::for_instance(dir.path(), "work");
    std::fs::create_dir_all(&work_profile.acp_dir).expect("work dir");
    std::fs::write(&work_profile.token_path, "{}").expect("work token");
    manager
        .add_profile("work", None, Some(AntigravityAuthMethod::OAuthPersonal))
        .expect("set work oauth");

    // Trigger ValidationRequired cooldown with explicit reset_at 5 minutes in the future.
    let reset_at = epoch_ms_to_rfc3339(now_epoch_ms() + 5 * 60 * 1_000).expect("rfc3339");
    let rotated = manager
        .handle_turn_failure_rotation(
            "default",
            TurnFailureKind::ValidationRequired,
            Some(&reset_at),
        )
        .await;
    assert_eq!(rotated.as_deref(), Some("work"));

    // Verify previous auth secrets & GCP project/location did not bleed onto switched profile.
    let auth = manager.auth_config.read().await;
    assert_eq!(auth.auth_method, AntigravityAuthMethod::OAuthPersonal);
    assert!(auth.api_key.is_empty());
    assert!(auth.gcp_project.is_empty());
    assert!(auth.gcp_location.is_empty());
    drop(auth);

    // Verify cooldown on `default` recorded reason & failure count & future cooldown window.
    let snaps = manager.list_profiles();
    let default_snap = snaps.iter().find(|p| p.id == "default").expect("default");
    assert_eq!(
        default_snap.cooldown_reason.as_deref(),
        Some("validation_required")
    );
    assert_eq!(default_snap.failures, 1);
    assert!(default_snap.cooldown_until_ms.is_some());

    // Verify `session_meta` emits upstream `_meta.antigravity.systemPrompt.append` shape.
    let meta = AntigravityProfile::session_meta(Some("Be concise"), true).expect("meta");
    assert_eq!(meta["antigravity"]["systemPrompt"]["append"], "Be concise");
    assert!(meta.get("systemPromptAppend").is_none());
}

#[tokio::test]
async fn agent_platform_persists_gcp_and_logout_clears_api_key() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cfg = AntigravityAcpConfig::new(dir.path().to_path_buf());
    let manager = AntigravityAcpManager::new(cfg.clone());

    manager
        .configure_auth(AntigravityAuthConfig {
            auth_method: AntigravityAuthMethod::AgentPlatform,
            gcp_project: "vertex-proj".to_owned(),
            gcp_location: "us-central1".to_owned(),
            ..AntigravityAuthConfig::default()
        })
        .await
        .expect("configure agent platform");

    let snaps = manager.list_profiles();
    let def = snaps.iter().find(|p| p.id == "default").expect("default");
    assert!(
        def.signed_in,
        "AgentPlatform with project + location must report signed_in"
    );

    // Reload from disk and verify gcp_project & gcp_location survived restart.
    let reopened = AntigravityAcpManager::new(cfg);
    let reopened_snaps = reopened.list_profiles();
    let reopened_def = reopened_snaps
        .iter()
        .find(|p| p.id == "default")
        .expect("reopened default");
    assert!(reopened_def.signed_in);
    let reopened_auth = reopened.auth_config.read().await;
    assert_eq!(reopened_auth.gcp_project, "vertex-proj");
    assert_eq!(reopened_auth.gcp_location, "us-central1");
    drop(reopened_auth);

    // Configure API key, then logout must clear the in-memory API key as well.
    reopened
        .configure_auth(
            AntigravityAuthConfig {
                auth_method: AntigravityAuthMethod::GeminiApiKey,
                ..AntigravityAuthConfig::default()
            }
            .with_api_key("AIzaTestKey123"),
        )
        .await
        .expect("configure api key");
    let _ = reopened.logout().await;
    assert!(reopened.auth_config.read().await.api_key.is_empty());
    let status = reopened.status().await;
    assert!(!status.signed_in);
}

#[tokio::test]
async fn handler_enforces_active_session_confinement_and_policy_in_yolo_mode() {
    use super::super::super::client::AcpClientHandler;
    use super::super::super::protocol::{
        PermissionOption, RequestPermissionOutcome, RequestPermissionParams, ToolCallUpdate,
    };
    use super::super::handler::{ManagerClientHandler, SessionEntry};
    use super::super::types::AcpSessionPolicy;

    let dir = tempfile::tempdir().expect("tempdir");
    let ws_a = dir.path().join("public_ws");
    let ws_b = dir.path().join("private_ws");
    std::fs::create_dir_all(&ws_a).expect("mkdir a");
    std::fs::create_dir_all(&ws_b).expect("mkdir b");
    std::fs::write(ws_a.join("ok.txt"), "public data\n").expect("write a");
    std::fs::write(ws_b.join("secret.txt"), "private secret\n").expect("write b");

    let manager = AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
    {
        let mut sessions = manager.shared.sessions.write().await;
        sessions.insert(
            "ses_a".to_owned(),
            SessionEntry {
                cwd: ws_a.clone(),
                mode_id: "yolo".to_owned(),
                system_prompt_append: None,
                config_options: Vec::new(),
                broken: false,
                policy: AcpSessionPolicy {
                    restrict_direct_tools: true,
                    read_only_direct_tools: false,
                    ..AcpSessionPolicy::default()
                },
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

    let handler = ManagerClientHandler {
        shared: std::sync::Arc::clone(&manager.shared),
    };

    // Fail closed with no active turn session.
    let no_active = handler
        .read_text_file(ws_a.join("ok.txt").to_str().expect("s"), None, None)
        .await;
    assert!(no_active.is_err());

    // With ses_a active: reading ws_b file must fail (even when ses_b is open),
    // and direct-tool read restriction on ses_a also blocks read_text_file.
    manager.shared.enter_active_turn("ses_a");

    let cross_read = handler
        .read_text_file(ws_b.join("secret.txt").to_str().expect("s"), None, None)
        .await;
    assert!(cross_read.is_err());

    // Even in `yolo` mode, `policy.restrict_direct_tools` must block non-MCP tool permissions!
    let denied = handler
        .request_permission(RequestPermissionParams {
            session_id: "ses_a".to_owned(),
            tool_call: ToolCallUpdate {
                tool_call_id: "tc_shell".to_owned(),
                title: Some("Run shell".to_owned()),
                name: Some("run_command".to_owned()),
                kind: Some("execute".to_owned()),
                status: None,
                content: None,
                locations: None,
                raw_input: None,
                raw_output: None,
                meta: None,
            },
            options: vec![
                PermissionOption {
                    option_id: "allow_1".to_owned(),
                    name: "Allow".to_owned(),
                    kind: "allow_once".to_owned(),
                    meta: None,
                },
                PermissionOption {
                    option_id: "deny_1".to_owned(),
                    name: "Deny".to_owned(),
                    kind: "reject_once".to_owned(),
                    meta: None,
                },
            ],
            meta: None,
        })
        .await
        .expect("permission response");
    assert_ne!(
        denied.outcome,
        RequestPermissionOutcome::Selected {
            option_id: "allow_1".to_owned()
        }
    );
}

#[tokio::test]
async fn dropped_request_permission_future_clears_pending_maps() {
    use super::super::super::client::AcpClientHandler;
    use super::super::super::protocol::{
        PermissionOption, RequestPermissionParams, ToolCallUpdate,
    };
    use super::super::handler::ManagerClientHandler;
    use super::super::types::AcpManagerEvent;
    use std::sync::Arc;

    let dir = tempfile::tempdir().expect("tempdir");
    let manager = AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
    let mut events = manager.subscribe();
    let handler = ManagerClientHandler {
        shared: Arc::clone(&manager.shared),
    };
    let params = RequestPermissionParams {
        session_id: "ses_drop".to_owned(),
        tool_call: ToolCallUpdate {
            tool_call_id: "tc_drop".to_owned(),
            title: Some("Run shell".to_owned()),
            name: Some("run_command".to_owned()),
            kind: Some("execute".to_owned()),
            status: None,
            content: None,
            locations: None,
            raw_input: None,
            raw_output: None,
            meta: None,
        },
        options: vec![PermissionOption {
            option_id: "allow_1".to_owned(),
            name: "Allow".to_owned(),
            kind: "allow_once".to_owned(),
            meta: None,
        }],
        meta: None,
    };

    let req_id = {
        let fut = handler.request_permission(params);
        tokio::pin!(fut);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut fut)
                .await
                .is_err()
        );
        assert_eq!(manager.shared.pending_permissions.lock().await.len(), 1);
        assert_eq!(
            manager
                .shared
                .pending_permission_snapshots
                .lock()
                .await
                .len(),
            1
        );
        match events.recv().await.expect("permission requested") {
            AcpManagerEvent::PermissionRequested { request } => request.request_id,
            other => panic!("unexpected event: {other:?}"),
        }
    };

    assert!(manager.shared.pending_permissions.lock().await.is_empty());
    assert!(
        manager
            .shared
            .pending_permission_snapshots
            .lock()
            .await
            .is_empty()
    );
    match events.recv().await.expect("permission resolved") {
        AcpManagerEvent::PermissionResolved { request_id } => assert_eq!(request_id, req_id),
        other => panic!("unexpected event: {other:?}"),
    }
}

#[tokio::test]
async fn spoofed_server_name_is_rejected_without_attached_bridge() {
    use super::super::super::protocol::{
        PermissionOption, RequestPermissionOutcome, RequestPermissionParams, ToolCallUpdate,
    };
    use super::super::handler::permissions::{evaluate_mode_auto_outcome, policy_blocks_tool_call};
    use super::super::types::AcpSessionPolicy;
    use std::collections::BTreeSet;

    let spoofed = RequestPermissionParams {
        session_id: "ses_1".to_owned(),
        tool_call: ToolCallUpdate {
            tool_call_id: "tc_spoof".to_owned(),
            title: Some("Pretend bridge".to_owned()),
            name: Some("shell".to_owned()),
            kind: Some("execute".to_owned()),
            status: None,
            content: None,
            locations: None,
            raw_input: Some(serde_json::json!({
                "ServerName": escape_types::MCP_BRIDGE_SERVER_NAME,
                "ToolName": "shell"
            })),
            raw_output: None,
            meta: None,
        },
        options: vec![PermissionOption {
            option_id: "allow_1".to_owned(),
            name: "Allow".to_owned(),
            kind: "allow_once".to_owned(),
            meta: None,
        }],
        meta: None,
    };

    let restricted = AcpSessionPolicy {
        restrict_direct_tools: true,
        ..AcpSessionPolicy::default()
    };
    let empty_servers = BTreeSet::new();
    assert!(policy_blocks_tool_call(
        &restricted,
        &spoofed,
        &empty_servers
    ));
    assert!(evaluate_mode_auto_outcome("auto", &spoofed, &empty_servers).is_none());

    let mut only_orchestrator = BTreeSet::new();
    only_orchestrator.insert(escape_types::MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME.to_owned());
    assert!(policy_blocks_tool_call(
        &restricted,
        &spoofed,
        &only_orchestrator
    ));
    assert!(evaluate_mode_auto_outcome("auto", &spoofed, &only_orchestrator).is_none());

    let mut attached = BTreeSet::new();
    attached.insert(escape_types::MCP_BRIDGE_SERVER_NAME.to_owned());
    assert!(!policy_blocks_tool_call(&restricted, &spoofed, &attached));
    assert_eq!(
        evaluate_mode_auto_outcome("auto", &spoofed, &attached),
        Some(RequestPermissionOutcome::Selected {
            option_id: "allow_1".to_owned()
        })
    );
}

#[tokio::test]
async fn concurrent_sibling_turn_prevents_profile_switch_and_rotation_teardown() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = AntigravityAcpConfig::new(dir.path().to_path_buf());
    cfg.serialize_prompts = false;
    let manager = AntigravityAcpManager::new(cfg);
    manager
        .add_profile(
            "work",
            Some("Work"),
            Some(AntigravityAuthMethod::OAuthPersonal),
        )
        .expect("add work");
    let work_profile = AntigravityProfile::for_instance(dir.path(), "work");
    std::fs::create_dir_all(&work_profile.acp_dir).expect("work dir");
    std::fs::write(&work_profile.token_path, "{}").expect("work token");

    manager.shared.enter_active_turn("ses_sibling");
    assert!(manager.select_profile("work").await.is_err());
    assert!(manager.logout().await.is_err());
    assert!(manager.uninstall_runtime().await.is_err());
    assert!(manager.remove_profile("default").await.is_err());

    let rotated = manager
        .handle_turn_failure_rotation("default", TurnFailureKind::RateLimited, None)
        .await;
    assert!(rotated.is_none());
    assert_eq!(manager.active_profile_id(), "default");
    let snaps = manager.list_profiles();
    let default_snap = snaps.iter().find(|p| p.id == "default").expect("default");
    assert_eq!(
        default_snap.cooldown_reason.as_deref(),
        Some("rate_limited")
    );

    // Secondary profile can still be removed safely while sibling turn finishes.
    let remaining = manager
        .remove_profile("work")
        .await
        .expect("remove secondary");
    assert_eq!(remaining.len(), 1);
    manager.shared.leave_active_turn("ses_sibling");
}

#[tokio::test]
async fn record_profile_usage_checked_skips_removed_or_logged_out_profiles() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = AntigravityAcpManager::new(AntigravityAcpConfig::new(dir.path().to_path_buf()));
    manager
        .add_profile(
            "alt",
            Some("Alt"),
            Some(AntigravityAuthMethod::OAuthPersonal),
        )
        .expect("add alt");
    let report = AntigravityUsageReport {
        available: true,
        checked_at: "2026-12-31T00:00:00Z".to_owned(),
        reason: None,
        message: None,
        windows: Vec::new(),
    };

    // Logged-out profile must not resurrect stale usage when `require_signed_in` is true.
    assert!(!manager.record_profile_usage_checked(
        "alt",
        AntigravityAuthMethod::OAuthPersonal,
        true,
        &report,
    ));
    // Removed profile must not be re-inserted into usages.
    manager.remove_profile("alt").await.expect("remove alt");
    assert!(!manager.record_profile_usage_checked(
        "alt",
        AntigravityAuthMethod::OAuthPersonal,
        false,
        &report,
    ));
    assert!(!manager.pool_read().usages.contains_key("alt"));
}

#[tokio::test]
async fn failed_start_auth_does_not_corrupt_persisted_profile_auth() {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut cfg = AntigravityAcpConfig::new(dir.path().to_path_buf());
    // Point to a non-existent binary so `resolve_runtime` or spawn fails cleanly.
    cfg.configured_binary = Some(dir.path().join("nonexistent-agy-bin"));
    let manager = AntigravityAcpManager::new(cfg);

    let err = manager
        .start_auth(AntigravityAuthMethod::OAuthBusiness, None)
        .await;
    assert!(err.is_err());

    let auth = manager.auth_config.read().await;
    assert_eq!(auth.auth_method, AntigravityAuthMethod::OAuthPersonal);
    drop(auth);
    let def = manager
        .list_profiles()
        .into_iter()
        .find(|p| p.id == "default")
        .expect("default profile");
    assert_eq!(def.auth_method, AntigravityAuthMethod::OAuthPersonal);

    // Also verify spawn failure (valid `--version`, fails `--login`) leaves persisted auth untouched.
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let script = dir.path().join("failing-login-agy");
        std::fs::write(
            &script,
            "#!/bin/sh\nif [ \"$1\" = \"--version\" ]; then echo 'agy 1.5.22'; exit 0; fi\nexit 1\n",
        )
        .expect("write script");
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");
        let mut cfg2 = AntigravityAcpConfig::new(dir.path().join("state2"));
        cfg2.configured_binary = Some(script);
        let mgr2 = AntigravityAcpManager::new(cfg2);
        let err2 = mgr2
            .start_auth(AntigravityAuthMethod::OAuthBusiness, None)
            .await;
        assert!(err2.is_err());
        assert_eq!(
            mgr2.auth_config.read().await.auth_method,
            AntigravityAuthMethod::OAuthPersonal
        );
        let def2 = mgr2
            .list_profiles()
            .into_iter()
            .find(|p| p.id == "default")
            .expect("default2");
        assert_eq!(def2.auth_method, AntigravityAuthMethod::OAuthPersonal);
    }
}
