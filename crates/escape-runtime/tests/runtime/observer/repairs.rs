//! Repair commands: interrupting an execution and cancelling a running tool.

use std::sync::Arc;
use std::time::Duration;

use escape_llm::LlmEvent;
use escape_runtime::{ObserverBinding, RepairCommand};
use serde_json::{Value, json};
use tokio::sync::mpsc;

use super::helpers::NeverExecutor;
use crate::support::*;

#[tokio::test]
async fn repair_worker_interrupts_the_execution() {
    let harness = Harness::new(
        vec![Script::HangAfter(vec![
            LlmEvent::StepStart,
            LlmEvent::TextStart,
            LlmEvent::TextDelta {
                delta: "partial".to_owned(),
            },
        ])],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let notifier = Arc::new(RecordingNotifier::default());
    let engine = observer_engine(
        FixedObserverModel::text(&json!({"action": "none"})),
        notifier,
        Arc::new(NeverExecutor),
    );
    let (sender, repairs) = mpsc::unbounded_channel();
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.start().await.expect("start");

    harness.enqueue("long answer").await;
    runtime.notify(&harness.session).await.expect("notify");
    harness.wait_for_event("session.text.delta").await;
    // Destructive repairs require a prior non-destructive ladder attempt.
    sender
        .send(RepairCommand::Checkpoint {
            session_id: harness.session.clone(),
            reply: None,
        })
        .expect("send checkpoint");
    sender
        .send(RepairCommand::Interrupt {
            session_id: harness.session.clone(),
            reply: None,
        })
        .expect("send interrupt");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    assert!(harness.sink.has("session.execution.interrupted"));
    assert!(!harness.sink.has("session.execution.succeeded"));
}

struct HangingTool {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl escape_tools::Tool for HangingTool {
    fn name(&self) -> &'static str {
        "hang_probe"
    }

    fn description(&self) -> &'static str {
        "tool that waits indefinitely until cancelled"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {}})
    }

    async fn execute(
        &self,
        _ctx: &escape_tools::ToolContext,
        _input: Value,
    ) -> Result<escape_tools::ToolResult, escape_tools::ToolError> {
        self.started.notify_one();
        futures_util::future::pending::<Result<escape_tools::ToolResult, escape_tools::ToolError>>()
            .await
    }
}

struct HangingProvider {
    started: Arc<tokio::sync::Notify>,
}

impl escape_runtime::ToolProvider for HangingProvider {
    fn tools(
        &self,
        _session: &escape_types::SessionInfo,
        _agent: &str,
    ) -> Vec<Arc<dyn escape_tools::Tool>> {
        vec![Arc::new(HangingTool {
            started: Arc::clone(&self.started),
        })]
    }
}

#[tokio::test]
async fn cancel_tool_cancels_the_running_tool_without_interrupting_the_turn() {
    let started = Arc::new(tokio::sync::Notify::new());
    let harness = Harness::new(
        vec![
            named_tool_script(
                "hang_probe",
                "call_hang",
                json!({"expectation": expectation()}),
            ),
            text_script("recovered after tool cancel"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let notifier = Arc::new(RecordingNotifier::default());
    let engine = observer_engine(
        FixedObserverModel::text(&json!({"action": "none"})),
        notifier,
        Arc::new(NeverExecutor),
    );
    let (sender, repairs) = mpsc::unbounded_channel();
    let runtime = harness.restart().with_observer(ObserverBinding {
        engine,
        goals: goals(&harness),
        repairs,
    });
    runtime.add_tool_provider(Arc::new(HangingProvider {
        started: Arc::clone(&started),
    }));
    runtime.start().await.expect("start");

    harness.enqueue("run hang_probe").await;
    runtime.notify(&harness.session).await.expect("notify");
    tokio::time::timeout(Duration::from_secs(5), started.notified())
        .await
        .expect("hang_probe started");

    // Destructive repairs require a prior non-destructive ladder attempt.
    sender
        .send(RepairCommand::Checkpoint {
            session_id: harness.session.clone(),
            reply: None,
        })
        .expect("send checkpoint");
    sender
        .send(RepairCommand::CancelTool {
            tool_call_id: "call_hang".to_owned(),
            reply: None,
        })
        .expect("send cancel_tool");

    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["type"], "ToolCancelledError");
    assert!(harness.sink.has("session.execution.succeeded"));
    assert!(!harness.sink.has("session.execution.interrupted"));
}
