//! Observer wiring: flight strips, nudges and execution failures.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_llm::LlmEvent;
use escape_observer::FlightStrip;
use escape_runtime::{ObserverBinding, RepairChannel};
use serde_json::json;

use super::helpers::wait_for_observer_inbox;
use crate::support::*;

#[tokio::test]
async fn observer_records_tool_strip() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_obs",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let engine = observer_engine(
        FixedObserverModel::text(&json!({"action": "none"})),
        Arc::clone(&notifier),
        executor,
    );
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine: Arc::clone(&engine),
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    harness.enqueue("go").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let recent = engine.registry().recent(&harness.session, 10);
    assert_eq!(recent.len(), 1);
    let strip = &recent[0];
    assert_eq!(strip.tool, "read");
    assert_eq!(strip.root_id, harness.session);
    assert_eq!(strip.session_id, harness.session);
    assert_eq!(strip.tool_call_id, "call_obs");
    assert_eq!(strip.expect_s, 5);
    assert_eq!(strip.intervene_s, 7);
    assert_eq!(strip.outcome.as_deref(), Some("ok"));
    assert_eq!(strip.state, escape_observer::StripState::Ok);
    assert!(strip.retryable);
    assert_eq!(strip.why, "read the greeting file");
}

#[tokio::test]
async fn overdue_strip_nudges_a_synthetic_message() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let engine = observer_engine(
        FixedObserverModel::text(&json!({
            "action": "nudge",
            "target": harness.session,
            "reason": "the shell call is overdue",
            "message": "check the overdue shell call"
        })),
        Arc::clone(&notifier),
        executor,
    );
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine: Arc::clone(&engine),
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    let strip = FlightStrip {
        id: escape_types::ObservationId::new().into_inner(),
        root_id: harness.session.clone(),
        session_id: harness.session.clone(),
        agent: "engineer".to_owned(),
        tool_call_id: "call_overdue".to_owned(),
        tool: "shell".to_owned(),
        why: "run a command and return its result".to_owned(),
        expect_s: 1,
        intervene_s: 0,
        started_ms: escape_types::now_millis(),
        ..FlightStrip::default()
    };
    engine.observe_start(strip);

    runtime.notify(&harness.session).await.expect("notify");
    let item = wait_for_observer_inbox(&harness).await;
    let text = item["payload"]["text"]
        .as_str()
        .or_else(|| item["text"].as_str());
    assert_eq!(text, Some("check the overdue shell call"));
    let target = item["payload"]["metadata"]["target"]
        .as_str()
        .or_else(|| item["metadata"]["target"].as_str());
    assert_eq!(target, Some(harness.session.as_str()));
}

#[tokio::test]
async fn failed_execution_reaches_the_observer() {
    let harness = Harness::new(
        vec![Script::Events(vec![
            LlmEvent::StepStart,
            LlmEvent::ProviderError {
                message: "provider exploded".to_owned(),
            },
        ])],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let notifier = Arc::new(RecordingNotifier::default());
    let (executor, repairs) = RepairChannel::new();
    let engine = observer_engine(
        FixedObserverModel::error("observer model offline"),
        Arc::clone(&notifier),
        executor,
    );
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    harness.enqueue("boom").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");
    assert!(harness.sink.has("session.execution.failed"));

    let deadline = Instant::now() + EVENT_WAIT;
    while !notifier.has_unavailable() {
        assert!(
            Instant::now() < deadline,
            "observer did not run after the execution failure"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
