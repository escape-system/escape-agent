//! End-to-end ACP client tests against the hermetic `fake_acp_agent`.
//!
//! No network, no Google account, no real `agy`: the fake speaks ACP v1 over
//! stdio so the client lifecycle, honest identity, permission flow, streaming
//! fan-out, cancellation and error mapping are all exercised deterministically.

#![cfg(unix)]

use std::sync::Arc;
use std::time::Duration;

use oc_antigravity::acp::AcpError;
use oc_antigravity::acp::client::{AutoApproveClient, DenyAllClient};
use oc_antigravity::acp::discovery::{AntigravityRuntime, RuntimeSource, RuntimeVersion};
use oc_antigravity::acp::process::RuntimeProcess;
use oc_antigravity::acp::protocol::{ContentBlock, SessionUpdate, ToolCallStatus};
use oc_antigravity::acp::session::AcpClient;

const TIMEOUT: Duration = Duration::from_secs(30);

fn fake_runtime() -> AntigravityRuntime {
    // The fake agent is built as a test-only binary of this crate.
    let program = std::path::PathBuf::from(env!("CARGO_BIN_EXE_fake_acp_agent"));
    AntigravityRuntime {
        program,
        source: RuntimeSource::Configured,
        version: RuntimeVersion::new(1, 5, 22),
    }
}

fn spawn() -> RuntimeProcess {
    let cwd = std::env::current_dir().expect("cwd");
    // The fake binary ignores the `acp` argument the runtime appends.
    RuntimeProcess::spawn(&fake_runtime(), &cwd, &[]).expect("spawn")
}

#[tokio::test]
async fn initialize_reports_honest_identity_and_capabilities() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    assert!(client.capabilities().can_load_session());
    assert!(client.capabilities().can_logout());
    let methods: Vec<&str> = client
        .auth_methods()
        .iter()
        .map(|m| m.id.as_str())
        .collect();
    assert_eq!(
        methods,
        ["oauth-personal", "gemini-api-key", "terminal-login"]
    );
    let terminal = client
        .auth_methods()
        .iter()
        .find(|m| m.id == "terminal-login")
        .expect("terminal method");
    assert!(!terminal.is_agent_flow());
    client.shutdown().await;
}

#[tokio::test]
async fn prompt_streams_updates_and_deny_all_rejects_permission() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    let mut updates = client.subscribe();
    let session = client
        .new_session(&std::env::current_dir().expect("cwd"), Vec::new(), TIMEOUT)
        .await
        .expect("session");
    assert_eq!(session.session_id, "sess_fake_1");

    let response = client
        .prompt(
            &session.session_id,
            vec![ContentBlock::text("run the tests")],
            TIMEOUT,
        )
        .await
        .expect("prompt");
    assert!(response.is_end_turn());

    // The fake streams "hel" + "lo"; DenyAllClient answers the permission
    // request with `cancelled` because no reject option is reached first.
    let mut text = String::new();
    while let Ok(event) = updates.try_recv() {
        if let SessionUpdate::AgentMessageChunk(chunk) = event.update
            && let ContentBlock::Text { text: part, .. } = chunk.content
        {
            text.push_str(&part);
        }
    }
    assert_eq!(text, "hello");
    client.shutdown().await;
}

#[tokio::test]
async fn cancel_is_a_notification_and_errors_are_typed() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    client.cancel("sess_fake_1").await.expect("cancel");
    // `session/close` is not advertised by the fake: refuse instead of sending.
    let error = client
        .close_session("sess_fake_1", TIMEOUT)
        .await
        .expect_err("unsupported");
    assert!(matches!(error, AcpError::Unsupported("session/close")));
    // An unknown request method maps the agent's JSON-RPC error.
    let error = client
        .connection()
        .request("no/such/method", None, TIMEOUT)
        .await
        .expect_err("method not found");
    assert!(matches!(error, AcpError::Agent { code: -32601, .. }));
    client.shutdown().await;
}

#[tokio::test]
async fn load_session_replays_history() {
    let process = spawn();
    let client = AcpClient::connect(process, Arc::new(DenyAllClient), TIMEOUT)
        .await
        .expect("connect");
    let mut updates = client.subscribe();
    client
        .load_session(
            "sess_existing",
            &std::env::current_dir().expect("cwd"),
            Vec::new(),
            TIMEOUT,
        )
        .await
        .expect("load");
    let event = updates.try_recv().expect("replayed update");
    assert_eq!(event.session_id, "sess_existing");
    assert!(matches!(event.update, SessionUpdate::UserMessageChunk(_)));
    client.shutdown().await;
}

#[tokio::test]
async fn auto_approve_selects_the_allow_option() {
    let process = spawn();
    let cwd = std::env::current_dir().expect("cwd");
    let handler = AutoApproveClient::new(vec![cwd.clone()]);
    let client = AcpClient::connect(process, Arc::new(handler), TIMEOUT)
        .await
        .expect("connect");
    let session = client
        .new_session(&cwd, Vec::new(), TIMEOUT)
        .await
        .expect("session");
    let response = client
        .prompt(&session.session_id, vec![ContentBlock::text("go")], TIMEOUT)
        .await
        .expect("prompt");
    assert_eq!(response.stop_reason, "end_turn");
    client.shutdown().await;
}

#[tokio::test]
async fn tool_call_updates_decode_status() {
    let update: SessionUpdate = serde_json::from_value(serde_json::json!({
        "sessionUpdate": "tool_call_update",
        "toolCallId": "call_1",
        "status": "completed",
        "content": [{"type": "content", "content": {"type": "text", "text": "ok"}}]
    }))
    .expect("update");
    match update {
        SessionUpdate::ToolCallUpdate(update) => {
            assert_eq!(update.tool_call_id, "call_1");
            assert_eq!(update.status, Some(ToolCallStatus::Completed));
        }
        other => panic!("unexpected {other:?}"),
    }
}

#[tokio::test]
async fn manager_reuses_runtime_handles_permissions_questions_plans_and_usage() {
    use oc_antigravity::acp::{
        AcpManagerEvent, AntigravityAcpConfig, AntigravityAcpManager, AntigravityAuthMethod,
        InstallPhase,
    };
    use std::collections::BTreeMap;

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.user_home = Some(tmp.path().to_path_buf());
    cfg.extra_env = vec![
        ("FAKE_RICH_CAPS".to_owned(), "1".to_owned()),
        ("FAKE_EMIT_RICH".to_owned(), "1".to_owned()),
    ];

    let manager = Arc::new(AntigravityAcpManager::new(cfg));
    let initial = manager.status().await;
    assert!(initial.available);
    assert_eq!(initial.version.as_deref(), Some("1.5.22"));
    assert_eq!(initial.install.phase, InstallPhase::Idle);

    let mut events = manager.subscribe();
    let workdir = tmp.path().join("repo");
    std::fs::create_dir_all(&workdir).expect("workdir");

    let s1 = manager
        .new_session(&workdir, Some("default"), Some("Be concise."))
        .await
        .expect("session 1");
    let s2 = manager
        .new_session(&workdir, Some("yolo"), None)
        .await
        .expect("session 2");
    assert_ne!(s1.session_id, s2.session_id);

    // Trigger prompt on session 1 (requires permission + ask_question elicitation)
    let mgr_clone = Arc::clone(&manager);
    let sid = s1.session_id.clone();
    let prompt_task = tokio::spawn(async move { mgr_clone.send_prompt(&sid, "hi", &[]).await });

    let mut saw_plan = false;
    let mut saw_perm = false;
    let mut saw_question = false;
    let deadline = tokio::time::Instant::now() + TIMEOUT;
    while (!saw_plan || !saw_perm || !saw_question) && tokio::time::Instant::now() < deadline {
        if let Ok(Ok(ev)) = tokio::time::timeout(Duration::from_secs(5), events.recv()).await {
            match ev {
                AcpManagerEvent::SessionUpdate { update, .. }
                    if update.get("sessionUpdate").and_then(|v| v.as_str()) == Some("plan") =>
                {
                    assert_eq!(update["entries"][0]["content"], "Check build");
                    saw_plan = true;
                }
                AcpManagerEvent::PermissionRequested { request } => {
                    saw_perm = true;
                    manager
                        .reply_permission(&request.request_id, Some("allow-once"))
                        .await
                        .expect("reply perm");
                }
                AcpManagerEvent::QuestionRequested { request } => {
                    saw_question = true;
                    assert_eq!(request.questions[0].header, "Question 1");
                    assert!(request.questions[0].allow_custom_answer);
                    let mut ans = BTreeMap::new();
                    ans.insert("q1".to_owned(), vec!["prod".to_owned()]);
                    manager
                        .reply_question(&request.request_id, Some(ans))
                        .await
                        .expect("reply question");
                }
                _ => {}
            }
        }
    }
    assert!(saw_plan && saw_perm && saw_question);

    let outcome = prompt_task.await.expect("join").expect("prompt completed");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert!(outcome.failure.is_none());

    // Simulate signed-in token file and check explicit usage probe
    std::fs::create_dir_all(manager.profile().acp_dir.clone()).expect("acp dir");
    std::fs::write(&manager.profile().token_path, "{}").expect("token file");
    let usage = manager.refresh_usage().await.expect("usage probe");
    assert!(usage.available);
    assert_eq!(usage.windows.len(), 2);
    assert_eq!(usage.windows[0].window_duration_mins, Some(300));

    // Config option & mode changes
    let upd_s = manager
        .set_session_config(&s1.session_id, "model", "claude-sonnet-4-6")
        .await
        .expect("set config");
    assert_eq!(upd_s.session_id, s1.session_id);
    let _ = manager
        .start_auth(
            AntigravityAuthMethod::GeminiApiKey,
            Some("AIzaTestKey123".to_owned()),
        )
        .await
        .expect("api key auth");
    manager.logout().await.expect("logout");
    assert!(!manager.profile().token_path.exists());
    manager.shutdown().await;
}

#[tokio::test]
async fn installer_downloads_validates_official_agent_name_and_uninstalls() {
    use flate2::Compression;
    use flate2::write::GzEncoder;
    use oc_antigravity::acp::{
        AntigravityInstaller, ArchiveFormat, InstallPhase, InstallerConfig, OFFICIAL_AGENT_NAME,
        ReleaseAsset, sha512_hex,
    };
    use std::io::Write;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    let fake_bytes = std::fs::read(env!("CARGO_BIN_EXE_fake_acp_agent")).expect("fake bin");
    let mut tar = Vec::new();
    let mut hdr = [0_u8; 512];
    let entry_name = b"bin/antigravity";
    hdr[..entry_name.len()].copy_from_slice(entry_name);
    hdr[100..108].copy_from_slice(b"0000755\0");
    hdr[124..136].copy_from_slice(format!("{:011o}\0", fake_bytes.len()).as_bytes());
    hdr[156] = b'0';
    hdr[257..263].copy_from_slice(b"ustar\0");
    hdr[263..265].copy_from_slice(b"00");
    hdr[148..156].fill(b' ');
    let sum: u32 = hdr.iter().map(|&b| u32::from(b)).sum();
    hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar.extend_from_slice(&hdr);
    tar.extend_from_slice(&fake_bytes);
    let rem = fake_bytes.len() % 512;
    if rem != 0 {
        tar.resize(tar.len() + (512 - rem), 0);
    }
    tar.resize(tar.len() + 1024, 0);
    let mut gz = GzEncoder::new(Vec::new(), Compression::fast());
    gz.write_all(&tar).expect("gz");
    let archive = gz.finish().expect("finish");
    let digest = sha512_hex(&archive);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let archive_serve = archive.clone();
    let srv = tokio::spawn(async move {
        if let Ok((mut sock, _)) = listener.accept().await {
            let mut buf = [0_u8; 1024];
            let _ = sock.read(&mut buf).await;
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                archive_serve.len()
            );
            let _ = sock.write_all(header.as_bytes()).await;
            let _ = sock.write_all(&archive_serve).await;
        }
    });

    let tmp = tempfile::tempdir().expect("tempdir");
    let mut cfg = InstallerConfig::new(tmp.path().to_path_buf());
    cfg.min_free_bytes = 1024;
    cfg.extra_env
        .insert("FAKE_AGENT_NAME".to_owned(), OFFICIAL_AGENT_NAME.to_owned());
    cfg.extra_env
        .insert("FAKE_VERSION".to_owned(), "1.5.22".to_owned());
    let installer = AntigravityInstaller::new(cfg);

    let asset = ReleaseAsset {
        version: "1.5.22".to_owned(),
        url: format!("http://{addr}/release.tar.gz"),
        sha512: Some(digest),
        sha256: None,
        executable_name: "antigravity".to_owned(),
        format: ArchiveFormat::TarGz,
    };
    let state = installer.install_asset(&asset).await.expect("install");
    assert_eq!(state.phase, InstallPhase::Installed);
    assert_eq!(state.active_version.as_deref(), Some("1.5.22"));
    let active_exe = state.active_path.as_ref().expect("active exe path");
    assert!(active_exe.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let locked_dir = active_exe.parent().expect("bin dir");
        assert_eq!(
            std::fs::metadata(locked_dir)
                .expect("meta")
                .permissions()
                .mode()
                & 0o222,
            0,
            "installed release directory must be read-only after atomic rename"
        );
    }

    let removed = installer.uninstall().await.expect("uninstall");
    assert_eq!(removed.phase, InstallPhase::Idle);
    srv.abort();
}

#[tokio::test]
async fn multi_profile_pool_switches_and_rotates_cleanly() {
    use oc_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager, AntigravityAuthMethod};

    let tmp = tempfile::tempdir().expect("tempdir");
    let cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    let manager = AntigravityAcpManager::new(cfg.clone());
    assert_eq!(manager.active_profile_id(), "default");

    let list = manager
        .add_profile(
            "work",
            Some("Work Account"),
            Some(AntigravityAuthMethod::OAuthPersonal),
        )
        .expect("add work profile");
    assert_eq!(list.len(), 2);

    // Mark both default & work as signed-in isolated OAuth profiles.
    std::fs::create_dir_all(manager.profile().acp_dir.clone()).expect("default acp dir");
    std::fs::write(manager.profile().token_path, "{}").expect("default token");

    let list = manager.select_profile("work").await.expect("select work");
    assert_eq!(manager.active_profile_id(), "work");
    assert!(list.iter().find(|p| p.id == "work").expect("work").active);
    std::fs::create_dir_all(manager.profile().acp_dir.clone()).expect("work acp dir");
    std::fs::write(manager.profile().token_path, "{}").expect("work token");

    // Manual pool rotation moves from `work` -> signed-in `default`.
    let rotated = manager
        .rotate_profile("manual_rotate")
        .await
        .expect("rotate ok");
    assert_eq!(rotated.as_deref(), Some("default"));
    assert_eq!(manager.active_profile_id(), "default");

    // Reopen manager from disk to verify persistence and secret-free registry.
    let reopened = AntigravityAcpManager::new(cfg);
    assert_eq!(reopened.active_profile_id(), "default");
    assert_eq!(reopened.list_profiles().len(), 2);
    let registry_raw =
        std::fs::read_to_string(tmp.path().join("acp-profiles.json")).expect("registry");
    assert!(!registry_raw.contains("AIza"), "no secrets persisted");

    let after_del = reopened.remove_profile("work").await.expect("remove work");
    assert_eq!(after_del.len(), 1);
}

fn drain_agent_chunks_without_replay(
    rx: &mut tokio::sync::broadcast::Receiver<oc_antigravity::acp::AcpManagerEvent>,
) -> String {
    use oc_antigravity::acp::AcpManagerEvent;
    use tokio::sync::broadcast::error::TryRecvError;

    let mut chunks = String::new();
    loop {
        match rx.try_recv() {
            Ok(AcpManagerEvent::SessionUpdate { update, .. }) => {
                assert_ne!(
                    update.get("sessionUpdate").and_then(|v| v.as_str()),
                    Some("user_message_chunk"),
                    "replayed chunk leaked into live updates: {update:?}"
                );
                if update.get("sessionUpdate").and_then(|v| v.as_str())
                    == Some("agent_message_chunk")
                    && let Some(text) = update.pointer("/content/text").and_then(|v| v.as_str())
                {
                    chunks.push_str(text);
                }
            }
            Ok(_) | Err(TryRecvError::Lagged(_)) => {}
            Err(TryRecvError::Empty | TryRecvError::Closed) => break,
        }
    }
    chunks
}

#[tokio::test]
async fn prepare_chat_session_with_policy_reattaches_and_suppresses_replay() {
    use oc_antigravity::acp::{AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager};

    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));

    let mgr1 = AntigravityAcpManager::new(cfg.clone());
    let (first, fresh1) = mgr1
        .prepare_chat_session_with_policy(
            &cwd,
            None,
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy::default(),
        )
        .await
        .expect("prepare first");
    assert!(fresh1);
    assert_eq!(first.session_id, "sess_fake_1");
    mgr1.shutdown().await;

    // Simulate daemon restart on the same state_dir.
    let mgr2 = AntigravityAcpManager::new(cfg);
    let mut rx = mgr2.subscribe();
    let (reloaded, fresh2) = mgr2
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&first.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy::default(),
        )
        .await
        .expect("prepare reload");
    assert!(
        !fresh2,
        "should reattach via session/load rather than creating fresh"
    );
    assert_eq!(reloaded.session_id, "sess_fake_1");
    assert_eq!(drain_agent_chunks_without_replay(&mut rx), "");

    let outcome = mgr2
        .send_prompt(&reloaded.session_id, "continue", &[])
        .await
        .expect("send_prompt after load");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert_eq!(drain_agent_chunks_without_replay(&mut rx), "hello");

    // Policy change forces a fresh ACP session instead of reusing or reloading.
    let (changed, fresh3) = mgr2
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&reloaded.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy {
                restrict_direct_tools: true,
                policy_key: Some("complex:l2".to_owned()),
                ..AcpSessionPolicy::default()
            },
        )
        .await
        .expect("policy switch");
    assert!(fresh3);

    let (changed2, fresh4) = mgr2
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&changed.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy {
                restrict_direct_tools: true,
                policy_key: Some("complex:l3".to_owned()),
                ..AcpSessionPolicy::default()
            },
        )
        .await
        .expect("second policy switch");
    assert!(fresh4);
    assert_ne!(changed2.session_id, changed.session_id);
    mgr2.shutdown().await;
}

#[tokio::test]
async fn prepare_chat_session_with_policy_falls_back_when_load_fails_or_path_unsafe() {
    use oc_antigravity::acp::{
        AcpManagerEvent, AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager,
    };

    let cwd = std::env::current_dir().expect("cwd");
    let fake_bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_fake_acp_agent"));

    // 1. Load failure fallback (FAKE_FAIL_LOAD=1).
    let tmp_fail = tempfile::tempdir().expect("tempdir fail");
    let mut cfg_fail = AntigravityAcpConfig::new(tmp_fail.path().to_path_buf());
    cfg_fail.configured_binary = Some(fake_bin.clone());
    cfg_fail.extra_env = vec![("FAKE_FAIL_LOAD".to_owned(), "1".to_owned())];
    let mgr_fail = AntigravityAcpManager::new(cfg_fail);
    let (summary, fresh) = mgr_fail
        .prepare_chat_session_with_policy(
            &cwd,
            Some("sess_missing_on_agent"),
            Some("default"),
            "gemini-2.5-pro",
            None,
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("fallback on load failure");
    assert!(fresh);
    assert_eq!(summary.session_id, "sess_fake_1");
    mgr_fail.shutdown().await;

    // 2. Path traversal / invalid character rejection.
    let tmp_bad = tempfile::tempdir().expect("tempdir bad");
    let mut cfg_bad = AntigravityAcpConfig::new(tmp_bad.path().to_path_buf());
    cfg_bad.configured_binary = Some(fake_bin.clone());
    let mgr_bad = AntigravityAcpManager::new(cfg_bad);
    let (summary_bad, fresh_bad) = mgr_bad
        .prepare_chat_session_with_policy(
            &cwd,
            Some("../escape"),
            Some("default"),
            "gemini-2.5-pro",
            None,
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("fallback on invalid session id");
    assert!(fresh_bad);
    assert_eq!(summary_bad.session_id, "sess_fake_1");
    mgr_bad.shutdown().await;

    // 3. Symlinked conversations/<sessionId>.db must reject session/load.
    let tmp_sym = tempfile::tempdir().expect("tempdir sym");
    let mut cfg_sym = AntigravityAcpConfig::new(tmp_sym.path().to_path_buf());
    cfg_sym.configured_binary = Some(fake_bin);
    let mgr_sym = AntigravityAcpManager::new(cfg_sym);
    let conv_dir = mgr_sym.profile().acp_dir.join("conversations");
    std::fs::create_dir_all(&conv_dir).expect("mkdir conv");
    let target = tempfile::NamedTempFile::new().expect("target");
    std::os::unix::fs::symlink(target.path(), conv_dir.join("sess_symlinked.db"))
        .expect("symlink db");
    let mut rx = mgr_sym.subscribe();
    let (summary_sym, fresh_sym) = mgr_sym
        .prepare_chat_session_with_policy(
            &cwd,
            Some("sess_symlinked"),
            Some("default"),
            "gemini-2.5-pro",
            None,
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("fallback on symlinked db");
    assert!(fresh_sym);
    assert_eq!(summary_sym.session_id, "sess_fake_1");
    while let Ok(ev) = rx.try_recv() {
        assert!(
            !matches!(ev, AcpManagerEvent::SessionUpdate { .. }),
            "symlinked session should never call session/load or emit replay"
        );
    }
    mgr_sym.shutdown().await;
}

#[tokio::test]
async fn update_pump_survives_replay_lag_and_streams_following_turn() {
    use oc_antigravity::acp::{AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager};

    let tmp = tempfile::tempdir().expect("tempdir lag");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    // Exceed EVENT_CAPACITY (2048) during session/load replay to force Broadcast lag.
    cfg.extra_env = vec![("FAKE_REPLAY_COUNT".to_owned(), "2400".to_owned())];
    let mgr = AntigravityAcpManager::new(cfg);
    let mut rx = mgr.subscribe();
    let (loaded, fresh) = mgr
        .prepare_chat_session_with_policy(
            &cwd,
            Some("sess_heavy_replay"),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("load heavy replay");
    assert!(!fresh);
    assert_eq!(loaded.session_id, "sess_heavy_replay");

    let outcome = mgr
        .send_prompt(&loaded.session_id, "after lag", &[])
        .await
        .expect("prompt after lag");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert_eq!(drain_agent_chunks_without_replay(&mut rx), "hello");
    mgr.shutdown().await;
}

#[tokio::test]
async fn child_exit_clears_stale_sessions_and_reattaches_session() {
    use oc_antigravity::acp::{AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager};

    let tmp = tempfile::tempdir().expect("tempdir crash");
    let marker = tmp.path().join("exited_once");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.extra_env = vec![(
        "FAKE_EXIT_ONCE_FILE".to_owned(),
        marker.display().to_string(),
    )];
    let mgr = AntigravityAcpManager::new(cfg);

    let (first, fresh1) = mgr
        .prepare_chat_session_with_policy(
            &cwd,
            None,
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("first session");
    assert!(fresh1);
    assert!(mgr.status().await.connected);

    let first_outcome = mgr
        .send_prompt(&first.session_id, "trigger exit after turn", &[])
        .await
        .expect("first prompt");
    assert_eq!(first_outcome.stop_reason, "end_turn");

    // Wait until the child EOF propagates and marks the connection closed.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while mgr.status().await.connected {
        assert!(
            tokio::time::Instant::now() < deadline,
            "expected exited fake_acp_agent to mark status.connected = false"
        );
        tokio::time::sleep(Duration::from_millis(5)).await;
    }

    let mut rx = mgr.subscribe();
    let (reattached, fresh2) = mgr
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&first.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            None,
            AcpSessionPolicy::default(),
        )
        .await
        .expect("reattach on respawned child");
    assert!(!fresh2);
    assert_eq!(reattached.session_id, first.session_id);
    assert!(mgr.status().await.connected);

    let second_outcome = mgr
        .send_prompt(&reattached.session_id, "after respawn", &[])
        .await
        .expect("second prompt");
    assert_eq!(second_outcome.stop_reason, "end_turn");
    assert_eq!(drain_agent_chunks_without_replay(&mut rx), "hello");
    mgr.shutdown().await;
}
