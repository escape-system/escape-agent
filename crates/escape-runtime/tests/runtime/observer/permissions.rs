//! Permission waits: a blocked tool must not open a flight strip early.

use std::sync::Arc;
use std::time::Duration;

use escape_runtime::{ObserverBinding, RepairChannel};
use serde_json::json;

use crate::support::*;

struct GatePermission {
    asked: Arc<tokio::sync::Notify>,
    release: Arc<tokio::sync::Notify>,
}

impl escape_runtime::PermissionHandler for GatePermission {
    fn resolve(
        &self,
        _request: escape_runtime::PermissionAsk,
    ) -> futures_util::future::BoxFuture<'static, escape_runtime::PermissionDecision> {
        let asked = Arc::clone(&self.asked);
        let release = Arc::clone(&self.release);
        Box::pin(async move {
            asked.notify_one();
            release.notified().await;
            escape_runtime::PermissionDecision::Allow
        })
    }
}

#[tokio::test]
async fn permission_wait_does_not_open_flight_strip_until_approved() {
    let asked = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let harness = Harness::new(
        vec![
            tool_script(
                "call_perm_wait",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("done after approval"),
        ],
        Arc::new(GatePermission {
            asked: Arc::clone(&asked),
            release: Arc::clone(&release),
        }),
        json!({}),
        Some(json!([{"action": "read", "resource": "*", "effect": "ask"}])),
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

    harness.enqueue("read with ask").await;
    runtime.notify(&harness.session).await.expect("notify");
    tokio::time::timeout(Duration::from_secs(5), asked.notified())
        .await
        .expect("permission asked");

    assert!(
        engine.registry().active(&harness.session).is_empty(),
        "flight strip must not open while blocked on user permission approval"
    );

    release.notify_one();
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let recent = engine.registry().recent(&harness.session, 10);
    assert_eq!(recent.len(), 1);
    assert_eq!(recent[0].tool_call_id, "call_perm_wait");
    assert_eq!(recent[0].state, escape_observer::StripState::Ok);
}
