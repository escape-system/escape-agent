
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
