//! Compaction cancellation and pre-start failure lifecycle: interrupted runs
//! never publish `ended`, and unresolvable models still retire inbox rows.

use std::time::Duration;

use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn cancelled_compaction_is_recorded_as_interrupted_not_failed() {
    let harness = Harness::new(vec![Script::Delayed {
        events: Vec::new(),
        delay: Duration::from_secs(30),
    }])
    .await;
    let inbox_id = harness.enqueue_compaction_steered().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    harness
        .sink
        .wait_for_event(
            Duration::from_secs(5),
            &format!("compaction start for inbox {inbox_id}"),
            |event| {
                event.kind == "session.compaction.started"
                    && event.data.get("inboxID").and_then(Value::as_str) == Some(inbox_id.as_str())
            },
        )
        .await;

    assert!(
        harness
            .runtime
            .interrupt(&harness.session)
            .await
            .expect("interrupt"),
        "the running compaction must be interrupted"
    );
    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "failed", "{rows:?}");
    assert_eq!(
        rows[0]["error"]["type"], "compaction.interrupted",
        "{rows:?}"
    );
    assert_eq!(rows[0]["inboxID"], inbox_id, "{rows:?}");

    let failed = harness
        .sink
        .wait_for_event(
            Duration::from_secs(10),
            &format!("session.compaction.failed for inbox {inbox_id}"),
            |event| event.kind == "session.compaction.failed",
        )
        .await;
    assert_eq!(failed.data["error"]["type"], "compaction.interrupted");
    assert_eq!(failed.data["inboxID"], inbox_id.as_str());
    assert!(
        !harness
            .sink
            .events
            .lock()
            .expect("events")
            .iter()
            .any(|event| event.kind == "session.compaction.ended"),
        "a cancelled compaction never publishes ended"
    );
}

#[tokio::test]
async fn prestart_compaction_failure_consumes_inbox_and_records_failed_row_and_event() {
    let harness = Harness::new(vec![]).await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                model: Some(json!({"providerID": "missing-provider", "id": "missing-model"})),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch unresolvable model");

    let inbox_id = harness.enqueue_compaction_steered().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");
    assert_eq!(rows.len(), 1, "expected durable failed row: {rows:?}");
    assert_eq!(rows[0]["status"], "failed", "{rows:?}");
    assert_eq!(rows[0]["inboxID"], inbox_id, "{rows:?}");
    assert!(
        harness.inbox().await.is_empty(),
        "inbox row must be retired even on pre-start failure"
    );

    harness
        .sink
        .wait_for_event(
            Duration::from_secs(10),
            &format!("session.compaction.failed for inbox {inbox_id}"),
            |event| {
                event.kind == "session.compaction.failed"
                    && event.data.get("inboxID").and_then(Value::as_str) == Some(inbox_id.as_str())
            },
        )
        .await;
    let events = harness.sink.events.lock().expect("events");
    assert!(
        events
            .iter()
            .any(|event| event.kind == "session.compaction.failed"
                && event.data.get("inboxID").and_then(Value::as_str) == Some(inbox_id.as_str())),
        "expected session.compaction.failed for inbox {inbox_id}: {:?}",
        events.iter().map(|e| &e.kind).collect::<Vec<_>>()
    );
}
