//! Regression tests for Wave 2 `escape-runtime` fixes:
//! - Idle parked actors do not block `is_idle_for_update()`
//! - Update resume checks `session_inbox` for idempotency and wakes pending rows
//! - Formatting-only passes do not clear unverified files or failed test checks
//! - `cancel_job_with_retry_cleanup` clears retry `idle_reason` and emits idle status
//! - `job(action="queue")` denies cross-sibling targets without `allow_peers`
//! - `job(action="notify")` emits `subagent.peer.message` with `metadata.messageID`
//! - `read_compact_tail` reads trailing lines/bytes accurately
//! - Foreman policy allows correlated answers and topic-optional coordinator replies

use std::sync::Arc;

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobKind, JobRunner, JobScheduleSpec, JobService, NewJob,
    RunnerResult, SystemClock,
};
use escape_runtime::JobTools;
use escape_runtime::job::output::read_compact_tail;
use escape_runtime::{RuntimeUpdateSnapshot, UpdateResumeContext, UpdateSessionSnapshot};
use escape_store::{Delivery, NewInbox, NewSession, NewSessionTree};
use escape_types::{VerifyStatus, now_millis};
use serde_json::{Value, json};

use crate::support::*;

#[derive(Debug, Default)]
struct NoopEvents;
impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

#[derive(Debug, Default)]
struct OkRunner;
impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

fn make_jobs(runtime: &escape_runtime::Runtime) -> Arc<JobService> {
    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ));
    let _ = runtime.clone().with_jobs(Arc::clone(&jobs));
    jobs
}

#[tokio::test]
async fn is_idle_for_update_returns_true_when_actor_is_parked_idle() {
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("ping").await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");
    assert!(
        harness.runtime.is_idle_for_update().await,
        "an idle parked actor must not block self-update drain"
    );
}

#[tokio::test]
async fn update_resume_checks_inbox_idempotency_and_wakes_pending_sessions() {
    let harness = Harness::new(
        vec![text_script("resumed")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let update_id = "upd_wave2";
    let msg_id = format!("msg_upd_resume_{update_id}_{}", harness.session);
    harness.runtime.pause_admission_for_update();
    harness
        .store
        .enqueue(NewInbox {
            id: msg_id.clone(),
            session_id: harness.session.clone(),
            kind: "synthetic".to_owned(),
            payload: json!({
                "text": "already queued resume",
                "metadata": {"source": "update_resume"},
            }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("enqueue");
    // Admission is paused, so no actor started yet.
    assert_eq!(harness.model.calls(), 0);

    let snapshot = RuntimeUpdateSnapshot {
        captured_at: now_millis(),
        sessions: vec![UpdateSessionSnapshot {
            session_id: harness.session.clone(),
            parent_id: None,
            peer_id: None,
            coordinator_id: None,
            root_id: harness.session.clone(),
            role: "primary".to_owned(),
            agent: "engineer".to_owned(),
            model: Some("test/alpha".to_owned()),
            directory: path(&harness.work),
            step: Some(1),
            step_cap: Some(20),
            waiting_permission: false,
            acp_session_id: None,
            acp_policy_signature: None,
            last_assistant_id: None,
            open_tool_calls: Vec::new(),
            active_goal_id: None,
            active_mission_id: None,
            was_busy: true,
        }],
        interrupted_jobs: Vec::new(),
    };
    let ctx = UpdateResumeContext {
        update_id,
        from_version: "1.0.0",
        to_version: "1.0.1",
        downtime_ms: 10,
        restored_permissions: 0,
        rolled_back: false,
        rollback_reason: None,
    };
    let summary = harness
        .runtime
        .resume_from_update_snapshot(&ctx, &snapshot)
        .await
        .expect("resume");
    assert_eq!(
        summary.resumed_sessions, 0,
        "existing inbox row must prevent duplicate resume enqueue"
    );
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("pending session woken and drained");
    assert_eq!(harness.model.calls(), 1);
}

#[tokio::test]
async fn fmt_only_pass_does_not_clear_unverified_files_or_failed_tests() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let root = &harness.session;
    harness
        .runtime
        .record_tree_mutation(root, &["crates/foo/src/lib.rs".to_owned()]);
    harness.runtime.record_tree_verification_status(
        root,
        "cargo test",
        VerifyStatus::Failed,
        Some(101),
    );
    harness.runtime.record_tree_verification_status(
        root,
        "cargo fmt --check",
        VerifyStatus::Passed,
        Some(0),
    );
    let (_, after_fmt) = harness.runtime.collect_tree_goal_linkage(root).await;
    assert!(
        after_fmt.iter().any(|item| item == "crates/foo/src/lib.rs"),
        "fmt-only pass must not clear unverified code files: {after_fmt:?}"
    );
    assert!(
        after_fmt.iter().any(|item| item.contains("cargo test")),
        "fmt-only pass must not clear failed cargo test: {after_fmt:?}"
    );

    harness.runtime.record_tree_verification_status(
        root,
        "cargo test -p foo",
        VerifyStatus::Passed,
        Some(0),
    );
    let (_, after_scoped) = harness.runtime.collect_tree_goal_linkage(root).await;
    assert!(
        after_scoped.iter().any(|item| item.contains("cargo test")),
        "scoped cargo test -p foo must not clear unscoped cargo test failure: {after_scoped:?}"
    );

    harness.runtime.record_tree_verification_status(
        root,
        "cargo test",
        VerifyStatus::Passed,
        Some(0),
    );
    let (_, after_match) = harness.runtime.collect_tree_goal_linkage(root).await;
    assert!(
        after_match.is_empty(),
        "matching cargo test pass should clear failure and unverified files: {after_match:?}"
    );
}

#[tokio::test]
async fn cancel_job_with_retry_cleanup_clears_retry_reason_and_emits_idle() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let jobs = make_jobs(&harness.runtime);
    let job_id = jobs
        .enqueue(
            "prompt".to_owned(),
            NewJob {
                kind: JobKind::Prompt,
                command: String::new(),
                cwd: harness.work.clone(),
                priority: 50,
                owner_session: Some(harness.session.clone()),
                notify_session_id: Some(harness.session.clone()),
                notify_on_finish: false,
                prompt: Some("retry me".to_owned()),
                reason: Some("Auto-retry #1 after HTTP 503".to_owned()),
                label: Some("runtime:auto_retry".to_owned()),
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: Some(JobScheduleSpec {
                    delay_ms: Some(60_000),
                    ..JobScheduleSpec::default()
                }),
            },
        )
        .await
        .expect("enqueue retry");
    harness
        .store
        .mark_session_idle_with_reason(&harness.session, now_millis(), "interrupted", Some("retry"))
        .await
        .expect("mark retry");

    let cancelled = harness
        .runtime
        .cancel_job_with_retry_cleanup(&job_id)
        .await
        .expect("cancel cleanup");
    assert!(cancelled);
    let node = harness
        .store
        .session_node(&harness.session)
        .await
        .expect("node")
        .expect("exists");
    assert_ne!(node.idle_reason.as_deref(), Some("retry"));
    assert!(
        harness
            .sink
            .data("session.status")
            .iter()
            .any(|event| event.pointer("/status/type").and_then(Value::as_str) == Some("idle")),
        "expected idle status event after cancelling auto_retry job: {:?}",
        harness.sink.data("session.status")
    );
}

#[tokio::test]
async fn job_queue_denies_cross_sibling_without_allow_peers_and_notify_emits_event() {
    let harness = Harness::new(
        vec![text_script("noted")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let _jobs = make_jobs(&harness.runtime);
    let worker_a = create_child(&harness, &harness.session, "ses_w2_a", "general").await;
    let worker_b = create_child(&harness, &harness.session, "ses_w2_b", "general").await;
    let job_tool = JobTools::new(harness.runtime.clone())
        .registry()
        .get("job")
        .cloned()
        .expect("job tool");

    let err = job_tool
        .execute(
            &tool_context(&harness, &worker_a),
            json!({
                "action": "queue",
                "command": "echo hi",
                "owner": worker_b,
            }),
        )
        .await
        .expect_err("sibling without allow_peers must be denied");
    assert!(
        err.message.contains("peer_messaging_denied"),
        "expected peer_messaging_denied, got: {}",
        err.message
    );

    let notified = job_tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "action": "notify",
                "session_id": worker_a,
                "text": "check lane output",
            }),
        )
        .await
        .expect("parent job notify succeeds");
    let msg_id = notified.metadata.expect("meta")["messageID"]
        .as_str()
        .expect("messageID")
        .to_owned();
    let msg = harness
        .store
        .get_message(&worker_a, &msg_id)
        .await
        .expect("get msg")
        .expect("msg exists");
    assert_eq!(
        msg.pointer("/metadata/messageID").and_then(Value::as_str),
        Some(msg_id.as_str())
    );
    assert!(
        harness
            .sink
            .data("subagent.peer.message")
            .iter()
            .any(|event| event["messageID"].as_str() == Some(msg_id.as_str())),
        "job notify must publish subagent.peer.message"
    );
    harness
        .runtime
        .wait_idle(&worker_a, IDLE_WAIT)
        .await
        .expect("worker_a idle after job notify");
}

#[tokio::test]
async fn foreman_allows_correlated_answer_and_topic_optional_reply() {
    let harness = Harness::new(
        vec![text_script("ok"), text_script("ok")],
        Arc::new(AllowAll),
        json!({"subagents": {"siblings": {"wake": false}}}),
        None,
    )
    .await;
    let now = now_millis();
    // Create organizer and foreman as root peers, and a worker under root.
    for (id, agent, role, depth, peer_id) in [
        (
            "ses_w2_org",
            "organizer",
            "coordinator",
            0,
            Some(harness.session.as_str()),
        ),
        (
            "ses_w2_fm",
            "foreman",
            "coordinator",
            0,
            Some(harness.session.as_str()),
        ),
        ("ses_w2_wk", "general", "subagent", 1, None),
    ] {
        harness
            .store
            .create_session_with_tree(
                NewSession {
                    id: id.to_owned(),
                    parent_id: peer_id.is_none().then(|| harness.session.clone()),
                    project_id: "prj_runtime_test".to_owned(),
                    directory: path(&harness.work),
                    title: Some(id.to_owned()),
                    agent: Some(agent.to_owned()),
                    model: Some(json!({"providerID": "test", "id": "alpha"})),
                    metadata: peer_id.map(|p| json!({ "peerID": p })),
                    permissions: None,
                    time_created: now,
                },
                NewSessionTree {
                    root_id: harness.session.clone(),
                    depth,
                    role: role.to_owned(),
                    spawn_allowed: role == "coordinator",
                },
            )
            .await
            .expect("create session");
    }

    let talk = subagent_tool(&harness, "talk");
    // Unsolicited worker -> foreman stays denied.
    let denied = talk
        .execute(
            &tool_context(&harness, "ses_w2_wk"),
            json!({"to": "ses_w2_fm", "kind": "note", "text": "ping"}),
        )
        .await
        .expect_err("unsolicited worker -> foreman must be denied");
    assert!(denied.message.contains("foreman_direct_denied"));

    // Foreman asks worker a question.
    let ask = talk
        .execute(
            &tool_context(&harness, "ses_w2_fm"),
            json!({"to": "ses_w2_wk", "kind": "question", "text": "status?"}),
        )
        .await
        .expect("foreman -> worker question succeeds");
    let ask_id = ask.metadata.expect("meta")["messageID"]
        .as_str()
        .expect("id")
        .to_owned();

    // Correlated answer worker -> foreman is allowed.
    talk.execute(
        &tool_context(&harness, "ses_w2_wk"),
        json!({
            "to": "ses_w2_fm",
            "kind": "answer",
            "reply_to": ask_id,
            "text": "green"
        }),
    )
    .await
    .expect("correlated answer to foreman succeeds");

    // Organizer -> foreman initiating note still requires topic.
    let missing_topic = talk
        .execute(
            &tool_context(&harness, "ses_w2_org"),
            json!({"to": "ses_w2_fm", "kind": "note", "text": "run checks"}),
        )
        .await
        .expect_err("initiating organizer -> foreman requires topic");
    assert!(missing_topic.message.contains("conveyor_topic_required"));

    // Correlated answer organizer -> foreman may omit topic.
    let org_ask = talk
        .execute(
            &tool_context(&harness, "ses_w2_org"),
            json!({"to": "ses_w2_fm", "kind": "question", "topic": "build", "text": "ready?"}),
        )
        .await
        .expect("organizer -> foreman with topic succeeds");
    let org_ask_id = org_ask.metadata.expect("meta")["messageID"]
        .as_str()
        .expect("id")
        .to_owned();
    talk.execute(
        &tool_context(&harness, "ses_w2_fm"),
        json!({
            "to": "ses_w2_org",
            "kind": "answer",
            "reply_to": org_ask_id,
            "text": "ready"
        }),
    )
    .await
    .expect("correlated answer may omit topic");
    harness
        .runtime
        .wait_idle("ses_w2_fm", IDLE_WAIT)
        .await
        .expect("foreman idle after organizer message");
}

#[test]
fn read_compact_tail_returns_trailing_lines_bounded() {
    let dir = tempfile::tempdir().expect("tempdir");
    let log = dir.path().join("job.log");
    let content = (0..100)
        .map(|i| format!("line-{i:03}"))
        .collect::<Vec<_>>()
        .join("\n");
    std::fs::write(&log, content).expect("write log");

    let tail = read_compact_tail(&log, 3, 256).expect("tail");
    assert_eq!(tail, "line-097\nline-098\nline-099");

    let capped = read_compact_tail(&log, 50, 20).expect("capped tail");
    assert!(capped.starts_with("...\n"));
    assert!(capped.ends_with("line-099"));
    assert!(capped.len() <= 24);
}
