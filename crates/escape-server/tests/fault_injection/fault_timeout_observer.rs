//! Scenario 6 (part 1): timeout/detach race and silent-tool ladder order.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_observer::RepairKind;
use serde_json::json;

use crate::runtime_harness::{EVENT_WAIT, HangProvider, RuntimeHarness};
use crate::server_harness::ServerHarness;
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn detach_wins_timeout_race_and_job_survives() {
    let harness = ServerHarness::new(
        vec![
            named_tool_script(
                "shell",
                "call_race",
                json!({
                    "command": "echo race-detach-build",
                    "lane": "fault-race",
                    "timeout": 300,
                    "expectation": expectation()
                }),
            ),
            text_script("race turn continued"),
        ],
        json!({}),
        |_| {},
    )
    .await;
    let sid = harness.session.clone();
    harness.prompt(&sid, "start timeout/detach race").await;
    let waits = harness.wait_for_waits(&sid, 1).await;
    let wait = &waits[0];
    let wait_id = wait["id"].as_str().expect("wait id").to_owned();
    let job_id = wait["targetID"].as_str().expect("job id").to_owned();
    let status = harness.background(&sid).await;
    assert_eq!(status, axum::http::StatusCode::NO_CONTENT);
    let detached = harness.waits(&sid).await;
    assert_eq!(detached[0]["status"], "detached");

    // Wait past the foreground timeout window: detach won, so the wait is not
    // timed out and the background job is not cancelled.
    tokio::time::sleep(Duration::from_millis(450)).await;
    let after_timeout = harness.waits(&sid).await;
    assert_eq!(after_timeout.len(), 1, "{after_timeout:?}");
    assert_eq!(after_timeout[0]["id"], wait_id);
    assert_eq!(after_timeout[0]["status"], "detached");
    assert!(after_timeout[0].get("settled").is_none());
    let job = harness.jobs.job(&job_id).await.expect("job exists");
    assert!(
        !matches!(
            job.state,
            escape_jobs::JobState::Cancelled | escape_jobs::JobState::Failed { .. }
        ),
        "timeout/detach race must not cancel the background job: {:?}",
        job.state
    );
    assert_eq!(
        harness
            .runner
            .started
            .load(std::sync::atomic::Ordering::SeqCst),
        1
    );
    harness.wait_for_assistant_text("race turn continued").await;

    harness.runner.release(1);
    harness.wait_for_job_notification(&job_id).await;
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if harness.waits(&sid).await.is_empty() {
            break;
        }
        assert!(Instant::now() < deadline, "detached wait never settled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn silent_tool_escalates_ladder_in_order() {
    let harness = RuntimeHarness::plain(
        vec![
            named_tool_script(
                "read",
                "call_read_fail",
                json!({"path": "missing.txt", "expectation": expectation()}),
            ),
            named_tool_script(
                "hang_probe",
                "call_hang",
                json!({"expectation": expectation()}),
            ),
            text_script("done after cancel"),
        ],
        json!({}),
    )
    .await;
    let started = Arc::new(tokio::sync::Notify::new());
    harness.runtime.add_tool_provider(Arc::new(HangProvider {
        started: Arc::clone(&started),
    }));
    harness.enqueue("run silent probe").await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
    tokio::time::timeout(Duration::from_secs(10), started.notified())
        .await
        .expect("hang_probe started");

    let first_cancel = apply_repair(
        &harness.repair,
        "call_hang",
        RepairKind::CancelTool,
        json!({}),
    )
    .await;
    assert!(
        !first_cancel.applied,
        "destructive-first must be refused: {first_cancel:?}"
    );
    assert!(
        first_cancel
            .detail
            .as_deref()
            .unwrap_or_default()
            .contains("non-destructive"),
        "{first_cancel:?}"
    );
    let notify = apply_repair(
        &harness.repair,
        &harness.session,
        RepairKind::Notify,
        json!({"message": "silent tool observed"}),
    )
    .await;
    assert!(notify.applied, "{notify:?}");
    let steer = apply_repair(
        &harness.repair,
        &harness.session,
        RepairKind::Steer,
        json!({"text": "report progress or stop"}),
    )
    .await;
    assert!(steer.applied, "{steer:?}");
    let requeue = apply_repair(
        &harness.repair,
        "call_read_fail",
        RepairKind::Requeue,
        json!({}),
    )
    .await;
    assert!(
        requeue.applied,
        "requeue of failed retryable read applies: {requeue:?}"
    );
    let checkpoint = apply_repair(
        &harness.repair,
        &harness.session,
        RepairKind::Checkpoint,
        json!({}),
    )
    .await;
    assert!(checkpoint.applied, "{checkpoint:?}");
    let cancel = apply_repair(
        &harness.repair,
        "call_hang",
        RepairKind::CancelTool,
        json!({}),
    )
    .await;
    assert!(
        cancel.applied,
        "cancel after non-destructive ladder applies: {cancel:?}"
    );

    let note_kinds = observer_note_repairs(&harness.store, &harness.session).await;
    for expected in ["notify", "steer", "requeue"] {
        assert!(
            note_kinds.iter().any(|kind| kind == expected),
            "durable observer {expected} note missing: {note_kinds:?}"
        );
    }
    let checkpoints = harness
        .store
        .checkpoints_for_session(&harness.session, 50)
        .await
        .expect("checkpoints");
    assert!(
        checkpoints
            .iter()
            .filter(|row| row.trigger == "observer.repair")
            .count()
            >= 2,
        "ladder checkpoint + destructive guard checkpoint: {checkpoints:?}"
    );
    let deadline = Instant::now() + EVENT_WAIT;
    while harness.sink.data("session.tool.failed").len() < 2 {
        assert!(Instant::now() < deadline, "cancelled tool never settled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let sink_kinds = harness.sink.kinds();
    let last_checkpoint = sink_kinds
        .iter()
        .rposition(|kind| kind == "checkpoint.created")
        .expect("checkpoint.created event");
    let failed = sink_kinds
        .iter()
        .rposition(|kind| kind == "session.tool.failed")
        .expect("tool.failed event");
    assert!(
        last_checkpoint < failed,
        "checkpoint must precede cancel effect: {sink_kinds:?}"
    );
}
