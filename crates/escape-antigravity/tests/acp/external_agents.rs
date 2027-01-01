use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use escape_antigravity::acp::{
    AcpError, AcpManagerEvent, AcpMcpBridgeTarget, AcpSessionPolicy, AntigravityAcpConfig,
    AntigravityAcpManager, AntigravityDriver, ExternalAgentDriver, ExternalAgentHub,
    GenericAcpConfig, GenericAcpDriver, PrepareExternalSessionRequest,
};
use escape_llm::Catalog;
use escape_types::{
    CLAUDE_ACP_PROVIDER_ID, CODEX_ACP_PROVIDER_ID, ExternalAgentAvailability,
    ExternalAgentDescriptor, ExternalAgentKind, ExternalAgentProtocol,
};
use tokio::sync::broadcast::error::TryRecvError;

fn fake_descriptor(
    id: &str,
    kind: ExternalAgentKind,
    protocol: ExternalAgentProtocol,
) -> ExternalAgentDescriptor {
    ExternalAgentDescriptor {
        id: id.to_owned(),
        provider_id: id.to_owned(),
        display_name: format!("Fake {id}"),
        vendor: "Anthropic".to_owned(),
        kind,
        protocol,
        description: "Hermetic fake ACP agent".to_owned(),
        binary_names: vec!["fake_acp_agent".to_owned()],
        default_args: Vec::new(),
        registry_id: None,
        min_version: None,
        recommended_version: None,
        install_hint: Some("missing".to_owned()),
        install_command: None,
        install_strategy: None,
        npm_package: None,
        companion_npm_packages: Vec::new(),
        github_release_repo: None,
        icon_id: None,
        login_binary: Some("fake".to_owned()),
        login_args: vec!["login".to_owned()],
        device_code_args: Vec::new(),
        supports_device_code: false,
        login_command: Some("fake login".to_owned()),
        docs_url: None,
        supports_profiles: false,
        tos_safe: true,
        control_plane_route: format!("/api/agents/{id}"),
        subscription_plans: Vec::new(),
        auth_methods: Vec::new(),
    }
}

fn fake_binary_path() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_fake_acp_agent"))
}

#[tokio::test]
async fn generic_acp_driver_lifecycle_end_to_end() {
    let workspace = tempfile::tempdir().expect("workspace");
    let driver = Arc::new(GenericAcpDriver::new(
        fake_descriptor(
            CLAUDE_ACP_PROVIDER_ID,
            ExternalAgentKind::ClaudeCode,
            ExternalAgentProtocol::AcpV1,
        ),
        GenericAcpConfig {
            configured_binary: Some(fake_binary_path()),
            lifecycle: None,
            mcp_bridge_exe: Some(PathBuf::from("/bin/echo")),
            serialize_prompts: true,
            extra_env: vec![("FAKE_VERSION".to_owned(), "2.3.4".to_owned())],
            client_file_reads: true,
            prompt_idle_timeout: Duration::from_secs(10),
            probe_timeout: Duration::from_secs(5),
            connect_timeout: Duration::from_secs(10),
        },
    ));

    // Before live connection, installed binary reports AuthRequired and stays out of picker.
    assert!(!driver.has_signed_in_profile());
    let pre = driver.status().await;
    assert!(pre.installed);
    assert!(!pre.signed_in);
    assert_eq!(pre.availability, ExternalAgentAvailability::AuthRequired);
    assert_eq!(pre.installed_version.as_deref(), Some("2.3.4"));

    // Attach MCP bridge target and register in hub.
    let hub = ExternalAgentHub::new();
    hub.register(Arc::clone(&driver) as Arc<dyn ExternalAgentDriver>);
    hub.set_mcp_bridge_all(Some(&AcpMcpBridgeTarget {
        server_url: Some("http://127.0.0.1:4096".to_owned()),
        bearer_token: Some("tok_test".to_owned()),
        bridge_file: None,
    }));
    assert!(driver.mcp_bridge_attached());

    let mut events = driver.subscribe();

    // prepare_chat_session opens a fresh session, applies model/variant, and populates models.
    let req = PrepareExternalSessionRequest {
        cwd: workspace.path().to_path_buf(),
        existing_session_id: None,
        session_mode: Some("default".to_owned()),
        model_id: format!("{CLAUDE_ACP_PROVIDER_ID}/claude-sonnet-4-6"),
        variant: Some("high".to_owned()),
        system_append: Some("Be concise".to_owned()),
        policy: AcpSessionPolicy {
            escape_session_id: Some("ses_generic_1".to_owned()),
            ..AcpSessionPolicy::default()
        },
    };
    let (summary, created_fresh) = driver.prepare_chat_session(&req).await.expect("prepare");
    assert!(created_fresh);
    assert!(driver.has_signed_in_profile());
    assert!(!driver.models().is_empty());

    let live_status = driver.status().await;
    assert_eq!(live_status.availability, ExternalAgentAvailability::Ready);
    assert!(live_status.signed_in);

    // Catalog resolution and fallback both work under the driver's provider_id.
    let empty_catalog = Catalog::from_snapshot("{}").expect("catalog");
    let resolved = driver
        .resolve_catalog_model(
            &empty_catalog,
            &format!("{CLAUDE_ACP_PROVIDER_ID}/claude-sonnet-4-6#high"),
        )
        .expect("resolved model");
    assert_eq!(resolved.provider.id, CLAUDE_ACP_PROVIDER_ID);
    assert_eq!(resolved.model.id, "claude-sonnet-4-6");
    let fallback = driver
        .fallback_resolved_model(&format!("{CLAUDE_ACP_PROVIDER_ID}/custom-model#low"))
        .expect("fallback");
    assert_eq!(fallback.provider.id, CLAUDE_ACP_PROVIDER_ID);
    assert_eq!(fallback.model.id, "custom-model");
    assert_eq!(fallback.variant.expect("variant").id, "low");

    // Reusing same cwd/policy/append reuses the session cleanly.
    let reuse_req = PrepareExternalSessionRequest {
        existing_session_id: Some(summary.session_id.clone()),
        ..req.clone()
    };
    let (reused, created_again) = driver
        .prepare_chat_session(&reuse_req)
        .await
        .expect("reuse session");
    assert!(!created_again);
    assert_eq!(reused.session_id, summary.session_id);

    // send_prompt streams SessionUpdate chunks, surfaces PermissionRequested, and finishes cleanly.
    let driver_for_prompt = Arc::clone(&driver);
    let sid_for_prompt = summary.session_id.clone();
    let prompt_task = tokio::spawn(async move {
        driver_for_prompt
            .send_prompt(&sid_for_prompt, "hello generic", &[])
            .await
    });

    let mut received_text = String::new();
    let mut saw_completed = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while tokio::time::Instant::now() < deadline && !saw_completed {
        match tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
            Ok(Ok(AcpManagerEvent::PermissionRequested { request })) => {
                let allow_id = request
                    .options
                    .iter()
                    .find(|opt| opt.kind == "allow_once")
                    .map(|opt| opt.option_id.clone())
                    .expect("allow option");
                driver
                    .reply_permission(&request.request_id, Some(&allow_id))
                    .await
                    .expect("reply permission");
            }
            Ok(Ok(AcpManagerEvent::SessionUpdate { update, .. })) => {
                if update.get("sessionUpdate").and_then(|v| v.as_str())
                    == Some("agent_message_chunk")
                    && let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str())
                {
                    received_text.push_str(text);
                }
            }
            Ok(Ok(AcpManagerEvent::TurnCompleted { stop_reason, .. })) => {
                assert_eq!(stop_reason, "end_turn");
                saw_completed = true;
            }
            Ok(Ok(_)) => {}
            other => panic!("unexpected event wait outcome: {other:?}"),
        }
    }
    let outcome = prompt_task.await.expect("join").expect("send_prompt");
    assert_eq!(outcome.session_id, summary.session_id);
    assert_eq!(outcome.stop_reason, "end_turn");
    assert_eq!(received_text, "hello");
    assert!(saw_completed);

    // Changing policy closes the stale session and opens a fresh one.
    let changed_req = PrepareExternalSessionRequest {
        existing_session_id: Some(summary.session_id.clone()),
        policy: AcpSessionPolicy {
            restrict_direct_tools: true,
            ..req.policy.clone()
        },
        ..req
    };
    let (fresh, was_created) = driver
        .prepare_chat_session(&changed_req)
        .await
        .expect("fresh after policy change");
    assert!(was_created);
    assert_ne!(fresh.session_id, summary.session_id);

    // list_sessions and close_session work cleanly.
    let listed = driver
        .list_sessions(Some(workspace.path()))
        .await
        .expect("list");
    assert!(listed.iter().any(|s| s.session_id == fresh.session_id));
    driver
        .close_session(&fresh.session_id)
        .await
        .expect("close");

    // shutdown tears down child process and clears verified_ready.
    driver.shutdown().await;
    assert!(!driver.has_signed_in_profile());
    assert!(matches!(
        events.try_recv(),
        Err(TryRecvError::Empty | TryRecvError::Closed)
    ));
}

#[tokio::test]
async fn generic_acp_driver_cancel_prompt_stops_stalled_turn() {
    let workspace = tempfile::tempdir().expect("workspace");
    let cancel_marker = workspace.path().join("cancelled.txt");
    let driver = Arc::new(GenericAcpDriver::new(
        fake_descriptor(
            CLAUDE_ACP_PROVIDER_ID,
            ExternalAgentKind::ClaudeCode,
            ExternalAgentProtocol::AcpV1,
        ),
        GenericAcpConfig {
            configured_binary: Some(fake_binary_path()),
            extra_env: vec![(
                "FAKE_STALL_UNTIL_CANCEL_FILE".to_owned(),
                cancel_marker.display().to_string(),
            )],
            connect_timeout: Duration::from_secs(10),
            prompt_idle_timeout: Duration::from_secs(10),
            ..GenericAcpConfig::default()
        },
    ));

    let session = driver
        .new_session(
            workspace.path(),
            Some("default"),
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("new_session");

    let driver_for_prompt = Arc::clone(&driver);
    let sid = session.session_id.clone();
    let prompt_task =
        tokio::spawn(async move { driver_for_prompt.send_prompt(&sid, "stall", &[]).await });

    tokio::time::sleep(Duration::from_millis(150)).await;
    driver
        .cancel_prompt(&session.session_id)
        .await
        .expect("cancel_prompt");

    let outcome = prompt_task.await.expect("join").expect("cancelled prompt");
    assert_eq!(outcome.stop_reason, "cancelled");
    assert!(cancel_marker.is_file());
    driver.shutdown().await;
}

#[tokio::test]
async fn generic_acp_driver_rejects_non_acp_protocol_honestly() {
    let workspace = tempfile::tempdir().expect("workspace");
    let driver = GenericAcpDriver::new(
        fake_descriptor(
            CODEX_ACP_PROVIDER_ID,
            ExternalAgentKind::Codex,
            ExternalAgentProtocol::CodexAppServer,
        ),
        GenericAcpConfig {
            configured_binary: Some(fake_binary_path()),
            ..GenericAcpConfig::default()
        },
    );

    let status = driver.status().await;
    assert!(status.installed);
    assert!(!status.signed_in);
    assert_eq!(status.availability, ExternalAgentAvailability::Unavailable);

    let err = driver
        .new_session(workspace.path(), None, None, AcpSessionPolicy::default())
        .await
        .expect_err("must reject non-ACP protocol");
    assert!(matches!(err, AcpError::Unsupported(_)));
}

#[tokio::test]
async fn antigravity_driver_exposes_label_notes_health_and_bridge_controls() {
    let dir = tempfile::tempdir().expect("tempdir");
    let manager = Arc::new(AntigravityAcpManager::new(AntigravityAcpConfig::new(
        dir.path().to_path_buf(),
    )));
    let driver = AntigravityDriver::new(Arc::clone(&manager));

    assert_eq!(driver.id(), "antigravity-acp");
    assert_eq!(driver.provider_id(), "antigravity-acp");
    assert_eq!(driver.runtime_label(), "Antigravity ACP");
    assert!(
        driver
            .policy_prompt_notes()
            .is_some_and(|n| n.contains("excludeDefaultComponents"))
    );
    assert_eq!(driver.max_turn_attempts(), 1);
    assert!(driver.pool_health(0).is_some());

    assert!(!driver.mcp_bridge_attached());
    driver.set_mcp_bridge(Some(AcpMcpBridgeTarget {
        server_url: Some("http://127.0.0.1:4096".to_owned()),
        ..AcpMcpBridgeTarget::default()
    }));
    assert!(driver.mcp_bridge_attached());
    driver.set_mcp_bridge(None);
    assert!(!driver.mcp_bridge_attached());
}
