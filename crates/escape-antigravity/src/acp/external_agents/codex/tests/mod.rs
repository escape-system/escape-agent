//! Unit and offline Unix integration tests for [`CodexAppServerDriver`].

#[cfg(unix)]
mod fake_codex;

use std::path::PathBuf;

use super::CodexSession;
use super::session::{approval_policy_for_mode, codex_reattach_matches};
use crate::acp::manager::AcpSessionPolicy;

fn sample_session() -> CodexSession {
    CodexSession {
        cwd: PathBuf::from("/workspace"),
        mode_id: "default".to_owned(),
        model_id: String::new(),
        variant: None,
        system_append: Some("stay".to_owned()),
        policy: AcpSessionPolicy::default(),
        active_turn: None,
    }
}

#[test]
fn reattach_requires_matching_cwd_append_and_policy() {
    let session = sample_session();
    assert!(codex_reattach_matches(
        &session,
        PathBuf::from("/workspace").as_path(),
        Some("stay"),
        &AcpSessionPolicy::default(),
    ));
    assert!(!codex_reattach_matches(
        &session,
        PathBuf::from("/other").as_path(),
        Some("stay"),
        &AcpSessionPolicy::default(),
    ));
    assert!(!codex_reattach_matches(
        &session,
        PathBuf::from("/workspace").as_path(),
        Some("changed"),
        &AcpSessionPolicy::default(),
    ));
    let policy = AcpSessionPolicy {
        restrict_direct_tools: true,
        ..AcpSessionPolicy::default()
    };
    assert!(!codex_reattach_matches(
        &session,
        PathBuf::from("/workspace").as_path(),
        Some("stay"),
        &policy,
    ));
}

#[test]
fn approval_policy_maps_modes_safely() {
    let normal = AcpSessionPolicy::default();
    let restricted = AcpSessionPolicy {
        restrict_direct_tools: true,
        ..AcpSessionPolicy::default()
    };
    assert_eq!(approval_policy_for_mode("default", &normal), "on-request");
    assert_eq!(approval_policy_for_mode("auto_edit", &normal), "on-request");
    assert_eq!(approval_policy_for_mode("yolo", &normal), "never");
    assert_eq!(approval_policy_for_mode("yolo", &restricted), "on-request");
}

#[cfg(unix)]
mod unix_integration {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::time::Duration;

    use escape_types::{CODEX_ACP_PROVIDER_ID, ExternalAgentAvailability};
    use serde_json::Value;

    use super::super::CodexAppServerDriver;
    use super::fake_codex::{
        FakeCodex, fake_driver, frames_by_method, wait_for_disconnect, wait_for_permission,
    };
    use crate::acp::error::AcpError;
    use crate::acp::external_agents::driver::{ExternalAgentDriver, PrepareExternalSessionRequest};
    use crate::acp::manager::{AcpManagerEvent, AcpSessionPolicy};

    #[tokio::test]
    async fn status_and_probe_models_handle_missing_binary_without_spawning() {
        let missing = PathBuf::from("/nonexistent/escape-codex-missing-bin");
        let driver = CodexAppServerDriver::new(Some(missing));
        let st = driver.status().await;
        assert_eq!(st.availability, ExternalAgentAvailability::NotInstalled);
        assert!(!st.installed);
        assert!(!st.signed_in);
        let err = driver.probe_models().await.expect_err("missing binary");
        assert!(matches!(err, AcpError::RuntimeNotFound(_)));
        assert!(driver.models().is_empty());
    }

    #[tokio::test]
    async fn status_probes_lazily_populates_models_and_respects_unauth_cooldown() {
        let fake = FakeCodex::new(false);
        let driver = fake_driver(&fake);
        assert!(fake.pids().is_empty(), "must not spawn on construction");
        let st = driver.status().await;
        assert_eq!(st.availability, ExternalAgentAvailability::Ready);
        assert!(st.signed_in);
        assert!(driver.is_live_connected().await);
        assert_eq!(driver.models().len(), 1);
        assert_eq!(driver.models()[0].id, "gpt-5-codex");
        assert_eq!(driver.models()[0].variants.len(), 2);
        let _ = driver.status().await;
        assert_eq!(fake.pids().len(), 1);
        assert_eq!(frames_by_method(&fake, "initialize").len(), 1);
        assert_eq!(frames_by_method(&fake, "account/read").len(), 1);
        assert_eq!(frames_by_method(&fake, "model/list").len(), 1);
        driver.shutdown().await;

        let unauth = FakeCodex::new(true);
        let unauth_driver = fake_driver(&unauth);
        let st1 = unauth_driver.status().await;
        assert_eq!(st1.availability, ExternalAgentAvailability::AuthRequired);
        assert!(!st1.signed_in);
        assert!(!unauth_driver.is_live_connected().await);
        let _ = unauth_driver.status().await;
        assert_eq!(unauth.pids().len(), 1, "cooldown must prevent respawning");
        unauth_driver.shutdown().await;
    }

    #[tokio::test]
    async fn thread_and_turn_forward_instructions_sandbox_model_and_effort() {
        let fake = FakeCodex::new(false);
        let driver = fake_driver(&fake);
        let ws = tempfile::tempdir().expect("ws");
        let req = PrepareExternalSessionRequest {
            cwd: ws.path().to_path_buf(),
            existing_session_id: None,
            session_mode: Some("auto_edit".to_owned()),
            model_id: format!("{CODEX_ACP_PROVIDER_ID}/gpt-5-codex#high"),
            variant: None,
            system_append: Some("Stay concise".to_owned()),
            policy: AcpSessionPolicy {
                restrict_direct_tools: true,
                ..AcpSessionPolicy::default()
            },
        };
        let (summary, created) = driver.prepare_chat_session(&req).await.expect("prepare");
        assert!(created);
        assert!(
            summary
                .config_options
                .iter()
                .any(|o| o["id"] == "model" && o["currentValue"] == "gpt-5-codex")
        );
        assert!(
            summary
                .config_options
                .iter()
                .any(|o| o["id"] == "effort" && o["currentValue"] == "high")
        );

        let ts = frames_by_method(&fake, "thread/start");
        assert_eq!(
            ts[0].pointer("/params/approvalPolicy"),
            Some(&Value::from("on-request"))
        );
        assert_eq!(
            ts[0].pointer("/params/sandbox"),
            Some(&Value::from("read-only"))
        );
        assert_eq!(
            ts[0].pointer("/params/developerInstructions"),
            Some(&Value::from("Stay concise"))
        );
        assert_eq!(
            ts[0].pointer("/params/model"),
            Some(&Value::from("gpt-5-codex"))
        );

        let out = driver
            .send_prompt(&summary.session_id, "hi", &[])
            .await
            .expect("prompt");
        assert_eq!(out.stop_reason, "end_turn");
        assert!(out.failure.is_none());
        let turn_one = frames_by_method(&fake, "turn/start");
        assert_eq!(
            turn_one[0].pointer("/params/model"),
            Some(&Value::from("gpt-5-codex"))
        );
        assert_eq!(
            turn_one[0].pointer("/params/effort"),
            Some(&Value::from("high"))
        );

        let reuse_req = PrepareExternalSessionRequest {
            existing_session_id: Some(summary.session_id.clone()),
            model_id: format!("{CODEX_ACP_PROVIDER_ID}/gpt-5-codex"),
            variant: Some(" low ".to_owned()),
            ..req
        };
        let (reused, fresh) = driver
            .prepare_chat_session(&reuse_req)
            .await
            .expect("reuse");
        assert!(!fresh);
        assert!(
            reused
                .config_options
                .iter()
                .any(|o| o["id"] == "effort" && o["currentValue"] == "low")
        );
        let _ = driver
            .send_prompt(&summary.session_id, "again", &[])
            .await
            .expect("prompt2");
        let turns = frames_by_method(&fake, "turn/start");
        assert_eq!(
            turns[1].pointer("/params/effort"),
            Some(&Value::from("low"))
        );
        driver.shutdown().await;
    }

    #[tokio::test]
    async fn turn_failed_reports_error_outcome_and_emits_turn_failed() {
        let fake = FakeCodex::new(false);
        let driver = fake_driver(&fake);
        let ws = tempfile::tempdir().expect("ws");
        let mut events = driver.subscribe();
        let s = driver
            .new_session(
                ws.path(),
                Some("default"),
                None,
                AcpSessionPolicy::default(),
            )
            .await
            .expect("session");
        let out = driver
            .send_prompt(&s.session_id, "fail", &[])
            .await
            .expect("prompt");
        assert_eq!(out.stop_reason, "error");
        let failure = out.failure.expect("failure populated");
        assert_eq!(failure.message, "quota exceeded on backend");
        assert_eq!(failure.code.as_deref(), Some("usageLimitExceeded"));

        let mut saw_failed = false;
        while let Ok(ev) = events.try_recv() {
            match ev {
                AcpManagerEvent::TurnFailed {
                    session_id,
                    failure,
                } if session_id == s.session_id => {
                    assert_eq!(failure.message, "quota exceeded on backend");
                    saw_failed = true;
                }
                AcpManagerEvent::TurnCompleted { session_id, .. } if session_id == s.session_id => {
                    panic!("failed turn must not emit TurnCompleted");
                }
                _ => {}
            }
        }
        assert!(saw_failed);
        driver.shutdown().await;
    }

    #[tokio::test]
    async fn reemit_pending_and_permission_seq_monotonic_across_reconnect() {
        let fake = FakeCodex::new(false);
        let driver = fake_driver(&fake);
        let ws = tempfile::tempdir().expect("ws");
        let mut events = driver.subscribe();
        let s1 = driver
            .new_session(ws.path(), None, None, AcpSessionPolicy::default())
            .await
            .expect("s1");
        let d1 = Arc::clone(&driver);
        let sid1 = s1.session_id.clone();
        let task1 = tokio::spawn(async move { d1.send_prompt(&sid1, "approve_exit", &[]).await });
        let req1 = wait_for_permission(&mut events).await;
        assert_eq!(req1, "perm_1");

        assert_eq!(driver.reemit_pending(Some("other")).await, 0);
        assert_eq!(driver.reemit_pending(Some(&s1.session_id)).await, 1);
        assert_eq!(wait_for_permission(&mut events).await, req1);
        assert_eq!(driver.reemit_pending(None).await, 1);
        assert_eq!(wait_for_permission(&mut events).await, req1);

        driver
            .reply_permission(&req1, Some("allow_once"))
            .await
            .expect("reply1");
        assert_eq!(driver.reemit_pending(None).await, 0);
        let _ = task1.await.expect("join1").expect("out1");
        wait_for_disconnect(&driver).await;

        let s2 = driver
            .new_session(ws.path(), None, None, AcpSessionPolicy::default())
            .await
            .expect("s2");
        let d2 = Arc::clone(&driver);
        let sid2 = s2.session_id.clone();
        let task2 = tokio::spawn(async move { d2.send_prompt(&sid2, "approve", &[]).await });
        let req2 = wait_for_permission(&mut events).await;
        assert_eq!(req2, "perm_2");
        driver
            .reply_permission(&req2, Some("reject_once"))
            .await
            .expect("reply2");
        let _ = task2.await.expect("join2").expect("out2");
        assert_eq!(fake.pids().len(), 2);
        driver.shutdown().await;
    }

    #[tokio::test]
    async fn cancel_prompt_interrupts_and_clears_active_turn() {
        let fake = FakeCodex::new(false);
        let driver = fake_driver(&fake);
        let ws = tempfile::tempdir().expect("ws");
        let s = driver
            .new_session(ws.path(), None, None, AcpSessionPolicy::default())
            .await
            .expect("session");
        let d = Arc::clone(&driver);
        let sid = s.session_id.clone();
        let task = tokio::spawn(async move { d.send_prompt(&sid, "stall", &[]).await });
        for _ in 0..250 {
            if driver
                .sessions
                .lock()
                .await
                .get(&s.session_id)
                .and_then(|entry| entry.active_turn.as_ref())
                .is_some()
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            driver.sessions.lock().await[&s.session_id]
                .active_turn
                .is_some(),
            "active_turn must be populated before cancel_prompt"
        );
        driver.cancel_prompt(&s.session_id).await.expect("cancel1");
        let out = task.await.expect("join").expect("cancelled");
        assert_eq!(out.stop_reason, "cancelled");
        assert!(
            driver.sessions.lock().await[&s.session_id]
                .active_turn
                .is_none()
        );
        driver.cancel_prompt(&s.session_id).await.expect("cancel2");
        let interrupts = frames_by_method(&fake, "turn/interrupt");
        assert_eq!(interrupts.len(), 2);
        assert_eq!(
            interrupts[0].pointer("/params/turnId"),
            Some(&Value::from("turn_1"))
        );
        assert!(interrupts[1].pointer("/params/turnId").is_none());
        driver.shutdown().await;
    }

    #[tokio::test]
    async fn multi_cwd_reuses_single_live_process_pid() {
        let fake = FakeCodex::new(false);
        let driver = fake_driver(&fake);
        let ws1 = tempfile::tempdir().expect("ws1");
        let ws2 = tempfile::tempdir().expect("ws2");
        let s1 = driver
            .new_session(ws1.path(), None, None, AcpSessionPolicy::default())
            .await
            .expect("s1");
        let s2 = driver
            .new_session(ws2.path(), None, None, AcpSessionPolicy::default())
            .await
            .expect("s2");
        assert_ne!(s1.session_id, s2.session_id);
        let pids = fake.pids();
        assert_eq!(pids.len(), 1, "both cwds must share one codex process PID");
        assert!(!pids[0].trim().is_empty());
        assert_eq!(frames_by_method(&fake, "thread/start").len(), 2);
        assert_eq!(
            driver
                .list_sessions(Some(&s1.cwd))
                .await
                .expect("list")
                .len(),
            1
        );
        assert_eq!(
            driver
                .list_sessions(Some(&s2.cwd))
                .await
                .expect("list")
                .len(),
            1
        );
        driver.shutdown().await;
    }
}
