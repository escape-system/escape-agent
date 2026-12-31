use std::time::Duration;

use crate::common::drain_agent_chunks_without_replay;

#[tokio::test]
async fn prepare_chat_session_with_policy_reattaches_and_suppresses_replay() {
    use escape_antigravity::acp::{AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager};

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
async fn custom_agent_is_spawned_once_and_config_change_resets_session() {
    use escape_antigravity::acp::{
        AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager, CUSTOM_AGENT_NAME,
    };

    let tmp = tempfile::tempdir().expect("tempdir");
    let cwd = std::env::current_dir().expect("cwd");
    let argv_log = tmp.path().join("argv.jsonl");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.extra_env = vec![("FAKE_ARGV_LOG".to_owned(), argv_log.display().to_string())];
    let mgr = AntigravityAcpManager::new(cfg);

    let (first, fresh1) = mgr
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

    let profile = mgr.profile();
    let agent_path = profile.custom_agent_path();
    let agent_content = std::fs::read_to_string(&agent_path).expect("agent markdown");
    assert!(agent_content.contains("excludeDefaultComponents: true"));
    assert!(agent_content.contains("inheritMcp: true"));
    assert!(agent_content.contains("\n# Escape Agent Harness\n"));

    let acp_launches = |log: &std::path::Path| -> Vec<Vec<String>> {
        std::fs::read_to_string(log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
            .filter_map(|value| value.get("argv").and_then(|v| v.as_array()).cloned())
            .map(|argv| {
                argv.into_iter()
                    .filter_map(|arg| arg.as_str().map(str::to_owned))
                    .collect::<Vec<_>>()
            })
            .filter(|argv| argv.iter().any(|arg| arg == "acp"))
            .collect()
    };
    let launched = acp_launches(&argv_log);
    assert_eq!(launched.len(), 1, "expected one acp launch: {launched:?}");
    let agent_pos = launched[0]
        .iter()
        .position(|arg| arg == "--agent")
        .expect("--agent in spawned argv");
    assert_eq!(
        launched[0].get(agent_pos + 1).map(String::as_str),
        Some(CUSTOM_AGENT_NAME)
    );

    // Unchanged agent config reuses the same child and ACP session.
    let (reused, fresh2) = mgr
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
        .expect("prepare reuse");
    assert!(!fresh2);
    assert_eq!(reused.session_id, first.session_id);
    assert_eq!(acp_launches(&argv_log).len(), 1);

    // Editing the generated agent file is detected: the child respawns and the ACP
    // session resets to a fresh session id.
    std::fs::write(&agent_path, b"---\ndescription: stale\n---\n# Stale\n").expect("edit agent");
    let (reset, fresh3) = mgr
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&reused.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy::default(),
        )
        .await
        .expect("prepare after agent edit");
    assert!(fresh3, "agent config change must reset the ACP session");
    // A respawned fake agent starts its session counter over at `sess_fake_1`.
    assert_eq!(reset.session_id, "sess_fake_1");
    assert_eq!(
        acp_launches(&argv_log).len(),
        2,
        "agent change must respawn child"
    );
    assert_eq!(
        std::fs::read_to_string(&agent_path).expect("rewritten agent"),
        profile.custom_agent_markdown()
    );

    // Stale recorded hash marker (e.g. upgrade across restart) also forces a fresh session.
    std::fs::write(
        profile.acp_dir.join("escape-agent-harness.hash"),
        b"stale-hash",
    )
    .expect("write stale marker");
    let (marker_reset, fresh4) = mgr
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&reset.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy::default(),
        )
        .await
        .expect("prepare after marker change");
    assert!(fresh4, "stale agent hash marker must reset the ACP session");
    assert_ne!(marker_reset.session_id, reset.session_id);

    // Deleting the generated custom agent file while leaving the hash marker intact
    // must also be treated as changed, forcing a respawn and fresh session.
    std::fs::remove_file(&agent_path).expect("delete agent file");
    let launches_before_delete = acp_launches(&argv_log).len();
    let (deleted_reset, fresh5) = mgr
        .prepare_chat_session_with_policy(
            &cwd,
            Some(&marker_reset.session_id),
            Some("yolo"),
            "gemini-2.5-pro",
            None,
            Some("Be helpful."),
            AcpSessionPolicy::default(),
        )
        .await
        .expect("prepare after agent delete");
    assert!(fresh5, "deleted agent file must reset the ACP session");
    assert_eq!(
        acp_launches(&argv_log).len(),
        launches_before_delete + 1,
        "deleted agent file must respawn child"
    );
    assert_eq!(
        std::fs::read_to_string(&agent_path).expect("recreated agent"),
        profile.custom_agent_markdown()
    );
    let _ = deleted_reset;

    mgr.shutdown().await;
}

#[tokio::test]
async fn prepare_chat_session_with_policy_falls_back_when_load_fails_or_path_unsafe() {
    use escape_antigravity::acp::{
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
    use escape_antigravity::acp::{AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager};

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
    use escape_antigravity::acp::{AcpSessionPolicy, AntigravityAcpConfig, AntigravityAcpManager};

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

    let mut saw_respawn_notice = false;
    while let Ok(ev) = rx.try_recv() {
        if let escape_antigravity::acp::AcpManagerEvent::SessionUpdate { session_id, update } = ev
            && session_id == first.session_id
            && update.get("sessionUpdate").and_then(|v| v.as_str()) == Some("notice")
            && update.get("code").and_then(|v| v.as_str()) == Some("runtime_respawned")
        {
            saw_respawn_notice = true;
        }
    }
    assert!(
        saw_respawn_notice,
        "expected runtime_respawned notice event after child exit and respawn"
    );

    let second_outcome = mgr
        .send_prompt(&reattached.session_id, "after respawn", &[])
        .await
        .expect("second prompt");
    assert_eq!(second_outcome.stop_reason, "end_turn");
    assert_eq!(drain_agent_chunks_without_replay(&mut rx), "hello");
    mgr.shutdown().await;
}

#[tokio::test]
async fn active_streaming_prompt_outlives_idle_timeout() {
    use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};

    let tmp = tempfile::tempdir().expect("tempdir stream");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.prompt_idle_timeout = Duration::from_millis(600);
    cfg.extra_env = vec![
        ("FAKE_STREAM_STEPS".to_owned(), "6".to_owned()),
        ("FAKE_STREAM_INTERVAL_MS".to_owned(), "160".to_owned()),
    ];
    let mgr = AntigravityAcpManager::new(cfg);
    let session = mgr
        .new_session(&cwd, Some("yolo"), None)
        .await
        .expect("new");
    let mut rx = mgr.subscribe();
    let outcome = mgr
        .send_prompt(&session.session_id, "long stream", &[])
        .await
        .expect("streaming prompt must not hit idle timeout");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert!(outcome.failure.is_none());
    assert_eq!(drain_agent_chunks_without_replay(&mut rx), "c0c1c2c3c4c5");
    mgr.shutdown().await;
}

#[tokio::test]
async fn idle_timeout_sends_session_cancel() {
    use escape_antigravity::acp::{AcpError, AntigravityAcpConfig, AntigravityAcpManager};

    let tmp = tempfile::tempdir().expect("tempdir stall");
    let cancel_file = tmp.path().join("cancel_method");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.prompt_idle_timeout = Duration::from_millis(120);
    cfg.extra_env = vec![(
        "FAKE_STALL_UNTIL_CANCEL_FILE".to_owned(),
        cancel_file.display().to_string(),
    )];
    let mgr = AntigravityAcpManager::new(cfg);
    let session = mgr
        .new_session(&cwd, Some("yolo"), None)
        .await
        .expect("new");
    let err = mgr
        .send_prompt(&session.session_id, "stall", &[])
        .await
        .expect_err("stalled prompt should time out");
    assert!(matches!(err, AcpError::Timeout(_)), "unexpected err: {err}");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while !cancel_file.exists() && tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&cancel_file).expect("cancel file written"),
        "session/cancel"
    );
    mgr.shutdown().await;
}

#[tokio::test]
async fn stale_running_prompt_recovers_via_session_cancel_and_marks_broken_if_wedged() {
    use escape_antigravity::acp::{
        AntigravityAcpConfig, AntigravityAcpManager, SessionDisposition,
    };

    let cwd = std::env::current_dir().expect("cwd");
    let fake_bin = std::path::PathBuf::from(env!("CARGO_BIN_EXE_fake_acp_agent"));

    // Case 1: agent clears stale running prompt once session/cancel is received.
    let tmp1 = tempfile::tempdir().expect("tempdir stale recover");
    let cancel_file = tmp1.path().join("cancel_seen");
    let mut cfg1 = AntigravityAcpConfig::new(tmp1.path().to_path_buf());
    cfg1.configured_binary = Some(fake_bin.clone());
    cfg1.extra_env = vec![
        ("FAKE_STALE_PROMPT_UNTIL_CANCEL".to_owned(), "1".to_owned()),
        (
            "FAKE_RECORD_CANCEL_FILE".to_owned(),
            cancel_file.display().to_string(),
        ),
    ];
    let mgr1 = AntigravityAcpManager::new(cfg1);
    let s1 = mgr1
        .new_session(&cwd, Some("yolo"), None)
        .await
        .expect("s1");
    let outcome = mgr1
        .send_prompt(&s1.session_id, "devam et", &[])
        .await
        .expect("should recover after session/cancel");
    assert_eq!(outcome.stop_reason, "end_turn");
    assert!(outcome.failure.is_none());
    assert_eq!(
        std::fs::read_to_string(&cancel_file).expect("cancel recorded"),
        "session/cancel"
    );
    mgr1.shutdown().await;

    // Case 2: agent stays wedged even after session/cancel -> marked Broken so next turn resets.
    let tmp2 = tempfile::tempdir().expect("tempdir stale wedged");
    let mut cfg2 = AntigravityAcpConfig::new(tmp2.path().to_path_buf());
    cfg2.configured_binary = Some(fake_bin);
    cfg2.extra_env = vec![("FAKE_STALE_PROMPT_ALWAYS".to_owned(), "1".to_owned())];
    let mgr2 = AntigravityAcpManager::new(cfg2);
    let s2 = mgr2
        .new_session(&cwd, Some("yolo"), None)
        .await
        .expect("s2");
    let outcome2 = mgr2
        .send_prompt(&s2.session_id, "devam et", &[])
        .await
        .expect("wedged stale prompt should return classified failure");
    let fail = outcome2.failure.expect("failure expected");
    assert_eq!(fail.code.as_deref(), Some("STALE_RUNNING_PROMPT"));
    assert_eq!(fail.disposition, SessionDisposition::Broken);
    mgr2.shutdown().await;
}

#[tokio::test]
async fn cancel_prompt_releases_parked_permission_and_sends_session_cancel() {
    use escape_antigravity::acp::{AcpManagerEvent, AntigravityAcpConfig, AntigravityAcpManager};
    use std::sync::Arc;

    let tmp = tempfile::tempdir().expect("tempdir cancel perm");
    let perm_file = tmp.path().join("perm_outcome");
    let cancel_file = tmp.path().join("cancel_seen");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.prompt_idle_timeout = Duration::from_millis(600);
    cfg.extra_env = vec![
        (
            "FAKE_PERM_OUTCOME_FILE".to_owned(),
            perm_file.display().to_string(),
        ),
        (
            "FAKE_RECORD_CANCEL_FILE".to_owned(),
            cancel_file.display().to_string(),
        ),
    ];
    let mgr = Arc::new(AntigravityAcpManager::new(cfg));
    let session = mgr
        .new_session(&cwd, Some("default"), None)
        .await
        .expect("new");
    let mut events = mgr.subscribe();
    let mgr_clone = Arc::clone(&mgr);
    let sid = session.session_id.clone();
    let task = tokio::spawn(async move { mgr_clone.send_prompt(&sid, "hi", &[]).await });

    // Wait for permission request to be parked.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let mut saw_perm = false;
    while tokio::time::Instant::now() < deadline {
        if let Ok(Ok(AcpManagerEvent::PermissionRequested { .. })) =
            tokio::time::timeout(Duration::from_millis(200), events.recv()).await
        {
            saw_perm = true;
            break;
        }
    }
    assert!(saw_perm, "expected parked permission request");

    // Wait past prompt_idle_timeout while permission is parked; prompt must stay alive!
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(
        !task.is_finished(),
        "prompt timed out while awaiting permission"
    );
    assert_eq!(mgr.status().await.pending_permissions.len(), 1);

    // Now cancel_prompt must release the parked permission AND send session/cancel.
    mgr.cancel_prompt(&session.session_id)
        .await
        .expect("cancel prompt");
    let out = task.await.expect("join").expect("cancelled turn completes");
    assert_eq!(out.stop_reason, "end_turn");
    assert!(mgr.status().await.pending_permissions.is_empty());
    let perm_deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while (!perm_file.exists() || !cancel_file.exists())
        && tokio::time::Instant::now() < perm_deadline
    {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        std::fs::read_to_string(&perm_file).expect("perm outcome written"),
        "cancelled"
    );
    assert_eq!(
        std::fs::read_to_string(&cancel_file).expect("cancel recorded"),
        "session/cancel"
    );
    mgr.shutdown().await;
}

#[tokio::test]
async fn cancel_prompt_waits_for_stop_acknowledgement() {
    use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
    use std::sync::Arc;

    let tmp = tempfile::tempdir().expect("tempdir cancel settle");
    let cancel_file = tmp.path().join("cancel_method");
    let cwd = std::env::current_dir().expect("cwd");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().to_path_buf());
    cfg.configured_binary = Some(std::path::PathBuf::from(env!(
        "CARGO_BIN_EXE_fake_acp_agent"
    )));
    cfg.prompt_idle_timeout = Duration::from_secs(10);
    cfg.extra_env = vec![(
        "FAKE_STALL_UNTIL_CANCEL_FILE".to_owned(),
        cancel_file.display().to_string(),
    )];
    let mgr = Arc::new(AntigravityAcpManager::new(cfg));
    let session = mgr
        .new_session(&cwd, Some("yolo"), None)
        .await
        .expect("new");
    let mgr_clone = Arc::clone(&mgr);
    let sid = session.session_id.clone();
    let task = tokio::spawn(async move { mgr_clone.send_prompt(&sid, "stall", &[]).await });

    // Give the prompt task time to dispatch session/prompt before cancelling.
    tokio::time::sleep(Duration::from_millis(150)).await;
    mgr.cancel_prompt(&session.session_id)
        .await
        .expect("cancel prompt");

    assert_eq!(
        std::fs::read_to_string(&cancel_file).expect("cancel ack written before return"),
        "session/cancel"
    );
    let out = task.await.expect("join").expect("cancelled turn outcome");
    assert_eq!(out.stop_reason, "cancelled");
    mgr.shutdown().await;
}
