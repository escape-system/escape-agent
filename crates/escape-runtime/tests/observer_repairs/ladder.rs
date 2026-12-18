//! Repair ladder runtime integration: notify/steer/requeue/checkpoint,
//! checkpoint-before-destructive, active-child guard, duplicate suppression
//! and checkpoint-failure fallback.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_observer::RepairKind;
use serde_json::json;

use crate::fixtures::{
    FailingProvider, HangingProvider, ScriptModel, expectation, text_events, tool_events,
};
use crate::receipts::{assert_refused, repair_verdict};
use crate::support::{
    HangingModel, Harness, ROOT, append_user, create_child, enqueue_user, wait_until_running,
};

async fn start_hanging(harness: &Harness) -> Arc<tokio::sync::Notify> {
    let started = Arc::new(tokio::sync::Notify::new());
    harness.runtime.add_tool_provider(Arc::new(HangingProvider {
        started: Arc::clone(&started),
    }));
    enqueue_user(harness, ROOT, "run the hanging probe").await;
    harness.runtime.notify(ROOT).await.expect("notify");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("hanging tool started");
    started
}

async fn wait_for_checkpoint_note(store: &escape_store::Store, session: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let rows = crate::fixtures::rows_of_kind(store, session, "observer").await;
        let found = rows.iter().any(|row| {
            let payload = row.get("payload").unwrap_or(row);
            payload
                .get("text")
                .and_then(serde_json::Value::as_str)
                .is_some_and(|text| text.contains("checkpoint failed"))
        });
        if found {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for checkpoint-failure fallback notify"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn notify_steer_checkpoint_then_cancel_with_duplicate_suppression() {
    let harness = Harness::with_receipts_model(
        json!({}),
        Arc::new(ScriptModel::new(vec![
            tool_events(
                "hang_probe",
                "call_hang",
                json!({"expectation": expectation()}),
            ),
            text_events("done"),
        ])),
    )
    .await;
    let _started = start_hanging(&harness).await;

    for (kind, args, repair) in [
        (
            RepairKind::Notify,
            json!({"message": "observer is watching"}),
            "notify",
        ),
        (
            RepairKind::Steer,
            json!({"text": "try a smaller step"}),
            "steer",
        ),
        (RepairKind::Checkpoint, json!({}), "checkpoint"),
    ] {
        let outcome = harness
            .apply(&repair_verdict(ROOT, kind, args))
            .await
            .expect("ladder step answers");
        assert!(
            outcome.applied,
            "ladder step {kind:?} must apply: {outcome:?}"
        );
        if repair != "checkpoint" {
            let rows = crate::fixtures::rows_of_kind(&harness.store, ROOT, "observer").await;
            assert!(
                rows.iter().any(|row| {
                    let payload = row.get("payload").unwrap_or(row);
                    payload
                        .pointer("/metadata/repair")
                        .and_then(serde_json::Value::as_str)
                        == Some(repair)
                }),
                "durable observer {repair} row must exist"
            );
        }
    }

    let outcome = harness
        .apply(&repair_verdict(
            "call_hang",
            RepairKind::CancelTool,
            json!({}),
        ))
        .await
        .expect("cancel answers");
    assert!(
        outcome.applied,
        "cancel after ladder must apply: {outcome:?}"
    );
    assert!(
        outcome
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("checkpoint")),
        "cancel detail must name its checkpoint: {outcome:?}"
    );

    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.sink.count("session.tool.failed") == 0 {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for tool.failed"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let kinds = harness.sink.kinds();
    let failed_at = kinds
        .iter()
        .position(|kind| kind == "session.tool.failed")
        .expect("tool failed event");
    let checkpoint_at = kinds
        .iter()
        .rposition(|kind| kind == "checkpoint.created")
        .expect("checkpoint event");
    assert!(
        checkpoint_at < failed_at,
        "checkpoint.created must commit before the destructive effect: {kinds:?}"
    );
    let rows = harness
        .store
        .checkpoints_for_session(ROOT, 50)
        .await
        .expect("checkpoints");
    assert!(rows.len() >= 2, "seed + destructive guard checkpoints");
    assert!(rows.iter().all(|row| row.trigger == "observer.repair"));
    assert_eq!(rows[0].state["schemaVersion"], 1);
    assert_eq!(rows[0].state["trigger"], "observer.repair");

    let duplicate = harness
        .apply(&repair_verdict(
            "call_hang",
            RepairKind::CancelTool,
            json!({}),
        ))
        .await
        .expect("duplicate cancel answers");
    assert_refused(&duplicate, "duplicate destructive");
    assert!(
        duplicate
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("duplicate destructive")),
        "second cancel must be suppressed as a duplicate: {duplicate:?}"
    );
}

#[tokio::test]
async fn checkpoint_failure_aborts_cancel_and_falls_back_to_notify() {
    let harness = Harness::with_receipts_model(
        json!({}),
        Arc::new(ScriptModel::new(vec![
            tool_events(
                "hang_probe",
                "call_hang",
                json!({"expectation": expectation()}),
            ),
            text_events("done"),
        ])),
    )
    .await;
    let _started = start_hanging(&harness).await;
    let seed = harness
        .apply(&repair_verdict(
            ROOT,
            RepairKind::Notify,
            json!({"message": "seed"}),
        ))
        .await
        .expect("notify seed");
    assert!(seed.applied);

    harness.runtime.inject_checkpoint_failure(true);
    let outcome = harness
        .apply(&repair_verdict(
            "call_hang",
            RepairKind::CancelTool,
            json!({}),
        ))
        .await
        .expect("cancel answers");
    assert_refused(&outcome, "checkpoint failure aborts destructive action");
    let detail = outcome.detail.as_deref().unwrap_or_default();
    assert!(detail.contains("checkpoint failed"), "detail: {detail}");
    assert!(
        detail.contains("notify"),
        "detail must name notify fallback: {detail}"
    );
    assert!(
        harness.runtime.active().iter().any(|id| id == ROOT),
        "the tool must not have been cancelled after a failed checkpoint"
    );
    wait_for_checkpoint_note(&harness.store, ROOT).await;

    harness.runtime.inject_checkpoint_failure(false);
    let retried = harness
        .apply(&repair_verdict(
            "call_hang",
            RepairKind::CancelTool,
            json!({}),
        ))
        .await
        .expect("cancel after fault clears");
    assert!(
        retried.applied,
        "cancel applies once checkpoint succeeds: {retried:?}"
    );
}

#[tokio::test]
async fn retry_tool_and_requeue_wire_idempotent_and_non_idempotent_tools() {
    let retry_harness = Harness::with_receipts_model(
        json!({}),
        Arc::new(ScriptModel::new(vec![
            tool_events(
                "read",
                "call_retry",
                json!({"path": "missing.txt", "expectation": expectation()}),
            ),
            text_events("done"),
        ])),
    )
    .await;
    enqueue_user(&retry_harness, ROOT, "read it").await;
    retry_harness
        .runtime
        .notify(ROOT)
        .await
        .expect("notify retry");
    retry_harness
        .runtime
        .wait_idle(ROOT, Duration::from_secs(10))
        .await
        .expect("idle retry");

    let first = retry_harness
        .apply(&repair_verdict(
            "call_retry",
            RepairKind::RetryTool,
            json!({}),
        ))
        .await
        .expect("retry_tool answer");
    assert!(first.applied, "retry_tool must be wired: {first:?}");
    assert!(
        first
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("requeued")),
        "detail must describe the requeue: {first:?}"
    );
    let _ = crate::fixtures::wait_for_repair_row(&retry_harness.store, ROOT, "requeue").await;
    let second = retry_harness
        .apply(&repair_verdict(
            "call_retry",
            RepairKind::Requeue,
            json!({}),
        ))
        .await
        .expect("idempotent requeue answer");
    assert!(second.applied, "repeat requeue is idempotent: {second:?}");
    assert!(
        second
            .detail
            .as_deref()
            .is_some_and(|detail| detail.contains("already pending")),
        "repeat requeue must not duplicate: {second:?}"
    );

    let non_idempotent = Harness::with_receipts_model(
        json!({}),
        Arc::new(ScriptModel::new(vec![
            tool_events(
                "write_probe",
                "call_bad_write",
                json!({"expectation": expectation()}),
            ),
            text_events("done"),
        ])),
    )
    .await;
    non_idempotent
        .runtime
        .add_tool_provider(Arc::new(FailingProvider));
    enqueue_user(&non_idempotent, ROOT, "write it").await;
    non_idempotent
        .runtime
        .notify(ROOT)
        .await
        .expect("notify write");
    non_idempotent
        .runtime
        .wait_idle(ROOT, Duration::from_secs(10))
        .await
        .expect("idle write");
    let refused = non_idempotent
        .apply(&repair_verdict(
            "call_bad_write",
            RepairKind::Requeue,
            json!({}),
        ))
        .await
        .expect("requeue refusal");
    assert_refused(&refused, "non-idempotent requeue");
    let detail = refused.detail.as_deref().unwrap_or_default();
    assert!(detail.contains("not idempotent"), "detail: {detail}");
    assert!(
        detail.contains("notify"),
        "detail must name notify fallback: {detail}"
    );
    let _ = crate::fixtures::wait_for_repair_row(&non_idempotent.store, ROOT, "notify").await;
}

#[tokio::test]
async fn coordinator_with_active_child_refuses_parent_interrupt() {
    let harness = Harness::with_model(json!({}), Arc::new(HangingModel)).await;
    let child = create_child(&harness, ROOT, "ses_active_child", ".").await;
    append_user(&harness, &child, "msg_child", "long running task").await;
    enqueue_user(&harness, &child, "start").await;
    harness.runtime.notify(&child).await.expect("notify child");
    wait_until_running(&harness.runtime, &child).await;

    let (reply, receipt) = tokio::sync::oneshot::channel();
    harness.send(escape_runtime::RepairCommand::Checkpoint {
        session_id: ROOT.to_owned(),
        reply: Some(reply),
    });
    let seed = receipt
        .await
        .expect("checkpoint receipt")
        .expect("checkpoint");
    assert!(seed.applied);
    let checkpoint = harness
        .store
        .latest_checkpoint(ROOT)
        .await
        .expect("checkpoint row")
        .expect("seed checkpoint exists");
    assert_eq!(
        checkpoint.state["activeChildren"],
        json!([child.clone()]),
        "checkpoint captures active children"
    );

    let (reply, receipt) = tokio::sync::oneshot::channel();
    harness.send(escape_runtime::RepairCommand::Interrupt {
        session_id: ROOT.to_owned(),
        reply: Some(reply),
    });
    let outcome = receipt
        .await
        .expect("interrupt receipt")
        .expect("interrupt verdict");
    assert_refused(&outcome, "parent with active child");
    let detail = outcome.detail.as_deref().unwrap_or_default();
    assert!(
        detail.contains("active child") || detail.contains("descendant"),
        "refusal must name the active child restriction: {detail}"
    );
    let _ = harness.runtime.interrupt(&child).await;
}

#[tokio::test]
async fn checkpoint_rows_exist_before_restart_and_compact() {
    let harness = Harness::with_receipts(json!({})).await;
    let child = create_child(&harness, ROOT, "ses_restart_child", ".").await;
    append_user(&harness, &child, "msg_restart_prompt", "fix the build").await;

    let seed = harness
        .apply(&repair_verdict(&child, RepairKind::Checkpoint, json!({})))
        .await
        .expect("child checkpoint");
    assert!(seed.applied);
    let restarted = harness
        .apply(&repair_verdict(
            &child,
            RepairKind::RestartSubagent,
            json!({"note": "child stalled"}),
        ))
        .await
        .expect("restart");
    assert!(restarted.applied, "restart must apply: {restarted:?}");
    let child_checkpoints = harness
        .store
        .checkpoints_for_session(&child, 10)
        .await
        .expect("child checkpoints");
    assert!(child_checkpoints.len() >= 2);
    assert!(
        child_checkpoints
            .iter()
            .all(|row| row.trigger == "observer.repair")
    );

    let root_seed = harness
        .apply(&repair_verdict(ROOT, RepairKind::Checkpoint, json!({})))
        .await
        .expect("root checkpoint");
    assert!(root_seed.applied);
    let compacted = harness
        .apply(&repair_verdict(ROOT, RepairKind::CompactContext, json!({})))
        .await
        .expect("compact");
    assert!(compacted.applied, "compact must apply: {compacted:?}");
    let root_checkpoints = harness
        .store
        .checkpoints_for_session(ROOT, 10)
        .await
        .expect("root checkpoints");
    assert!(root_checkpoints.len() >= 2);
    assert!(harness.sink.count("checkpoint.created") >= 4);
}
