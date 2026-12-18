//! Shared observer test helpers: repair doubles and synthetic inbox waiting.

use std::time::{Duration, Instant};

use escape_observer::{ObserverError, RepairExecutor, RepairOutcome};
use serde_json::{Value, json};

use crate::support::*;

pub(super) struct NeverExecutor;

impl RepairExecutor for NeverExecutor {
    fn apply<'a>(
        &'a self,
        _verdict: &'a escape_observer::ObserverVerdict,
    ) -> escape_observer::BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        Box::pin(async {
            Err(ObserverError::Executor(
                "this test does not execute repairs".to_owned(),
            ))
        })
    }
}

pub(super) async fn wait_for_observer_inbox(harness: &Harness) -> Value {
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let inbox = harness
            .store
            .list_inbox(&harness.session)
            .await
            .expect("inbox");
        if let Some(item) = inbox.iter().find(|item| {
            item.get("type").and_then(Value::as_str) == Some("synthetic")
                && item["payload"]["metadata"]["observer"] == json!(true)
        }) {
            return item.clone();
        }
        let messages = harness.messages().await;
        if let Some(message) = messages.iter().find(|message| {
            message.get("type").and_then(Value::as_str) == Some("synthetic")
                && message["metadata"]["observer"] == json!(true)
        }) {
            return message.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for an observer synthetic message"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}
