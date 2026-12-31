//! Manual compaction delivery through the inbox: success, active state while
//! running, and terminal failures without retries.

use std::time::{Duration, Instant};

use escape_llm::LlmEvent;
use serde_json::Value;

use crate::support::*;

#[tokio::test]
async fn manual_compaction_consumes_row_and_completes() {
    let harness = Harness::new(vec![text_script("## Objective\nhandoff summary")]).await;
    let id = harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert!(
        harness.inbox().await.is_empty(),
        "inbox row {id} must be consumed"
    );
    assert_eq!(rows.len(), 1, "exactly one compaction message");
    let compaction = &rows[0];
    assert_eq!(compaction["status"], "completed");
    assert_eq!(compaction["reason"], "manual");
    assert!(
        compaction["summary"]
            .as_str()
            .is_some_and(|summary| summary.contains("handoff summary"))
    );

    // The compaction request carries the transcript plus the summary prompt and
    // preserves tool definitions with `tool_choice: "none"` for cache hits, and
    // never produces a fake assistant turn.
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    assert!(!requests[0].tools.is_empty());
    assert_eq!(requests[0].options.tool_choice.as_deref(), Some("none"));
    assert!(
        harness
            .messages()
            .await
            .iter()
            .all(|message| message.get("type").and_then(Value::as_str) != Some("assistant"))
    );

    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("session idle after compaction");
    assert!(
        harness
            .sink
            .kinds()
            .iter()
            .all(|kind| !kind.starts_with("session.execution.")),
        "compaction must not fake an execution event"
    );
}

#[tokio::test]
async fn manual_compaction_is_active_while_running() {
    let harness = Harness::new(vec![Script::Delayed {
        events: vec![
            LlmEvent::TextStart,
            LlmEvent::TextDelta {
                delta: "## Objective\nslow handoff".to_owned(),
            },
            LlmEvent::TextEnd {
                text: "## Objective\nslow handoff".to_owned(),
            },
            LlmEvent::Finish {
                reason: "stop".to_owned(),
                usage: usage(),
            },
        ],
        delay: Duration::from_millis(300),
    }])
    .await;
    harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let deadline = Instant::now() + Duration::from_secs(5);
    while harness.model.calls() == 0 {
        assert!(Instant::now() < deadline, "compaction never started");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    assert!(
        harness.runtime.active().contains(&harness.session),
        "session must report active during compaction"
    );

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert_eq!(rows[0]["status"], "completed");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("session idle after compaction");
}

#[tokio::test]
async fn failed_compaction_consumes_row_without_retrying() {
    let harness = Harness::new(vec![Script::Fail]).await;
    let id = harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert!(
        harness.inbox().await.is_empty(),
        "inbox row {id} must be consumed"
    );
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "failed");
    assert!(
        rows[0]["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty())
    );
    assert_eq!(
        harness.model.calls(),
        1,
        "the failed compaction must not retry"
    );

    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("session idle after failed compaction");

    // Give a hypothetical retry loop time to enqueue or call again.
    tokio::time::sleep(Duration::from_millis(150)).await;
    assert!(harness.inbox().await.is_empty());
    assert_eq!(harness.model.calls(), 1);
    assert_eq!(harness.compaction_rows().await.len(), 1);
    assert!(
        !harness
            .sink
            .kinds()
            .iter()
            .any(|kind| kind == "session.execution.failed")
    );
}

#[tokio::test]
async fn failed_manual_compaction_records_reason_manual_and_compaction_error() {
    let harness = Harness::new(vec![Script::Fail]).await;
    let id = harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert!(
        harness.inbox().await.is_empty(),
        "inbox row {id} must be consumed"
    );
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row["status"], "failed");
    assert_eq!(row["reason"], "manual");
    assert_eq!(row["error"]["type"], "CompactionError");
    assert!(
        row["error"]["message"]
            .as_str()
            .is_some_and(|message| !message.is_empty()),
        "the failure carries the provider message: {row}"
    );
    assert_eq!(harness.model.calls(), 1, "the failure is not retried");
}

/// A failed manual compaction is not a turn execution: it must leave the
/// session's durable `outcome` (the result of the last completed execution)
/// untouched instead of flipping a succeeded session to failed.
#[tokio::test]
async fn failed_manual_compaction_preserves_the_last_execution_outcome() {
    let harness = Harness::new(vec![Script::Fail]).await;
    harness
        .store
        .mark_session_idle(&harness.session, escape_types::now_millis(), "succeeded")
        .await
        .expect("seed outcome");
    harness.enqueue_compaction().await;
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");

    let rows = harness
        .wait_compaction_settled(Duration::from_secs(10))
        .await;
    assert_eq!(rows[0]["status"], "failed");
    harness
        .runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("session idle after failed compaction");

    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session row")
        .expect("session exists");
    assert_eq!(
        session["outcome"], "succeeded",
        "a failed compaction must not replace the last execution outcome: {session}"
    );
}
