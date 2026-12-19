//! Shared doubles for the P0-4b liveness and repair-ladder tests.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use escape_llm::{LlmEvent, LlmRequest, LlmStream, Usage};
use escape_runtime::ModelClient;
use escape_store::{MessageQuery, Order};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};

/// Deterministic clock anchored to the real process monotonic reading so
/// strips created by `flight_strip` compare consistently until advanced.
pub(crate) struct TestClock {
    wall: AtomicI64,
    mono: AtomicI64,
}

impl TestClock {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            wall: AtomicI64::new(escape_types::now_millis()),
            mono: AtomicI64::new(escape_observer::clock::process_mono_ms()),
        })
    }

    pub(crate) fn advance(&self, ms: i64) {
        self.wall.fetch_add(ms, Ordering::SeqCst);
        self.mono.fetch_add(ms, Ordering::SeqCst);
    }

    pub(crate) fn now_mono(&self) -> i64 {
        self.mono.load(Ordering::SeqCst)
    }
}

impl escape_observer::Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.wall.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> i64 {
        self.mono.load(Ordering::SeqCst)
    }
}

fn usage() -> Usage {
    Usage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        total_tokens: Some(15),
        ..Usage::default()
    }
}

pub(crate) fn text_events(text: &str) -> Vec<LlmEvent> {
    vec![
        LlmEvent::StepStart,
        LlmEvent::TextStart,
        LlmEvent::TextDelta {
            delta: text.to_owned(),
        },
        LlmEvent::TextEnd {
            text: text.to_owned(),
        },
        LlmEvent::Finish {
            reason: "stop".to_owned(),
            usage: usage(),
        },
    ]
}

pub(crate) fn tool_events(name: &str, call_id: &str, input: Value) -> Vec<LlmEvent> {
    let text = input.to_string();
    vec![
        LlmEvent::StepStart,
        LlmEvent::TextStart,
        LlmEvent::TextDelta {
            delta: "working".to_owned(),
        },
        LlmEvent::TextEnd {
            text: "working".to_owned(),
        },
        LlmEvent::ToolInputStart {
            id: call_id.to_owned(),
            name: name.to_owned(),
        },
        LlmEvent::ToolInputDelta {
            id: call_id.to_owned(),
            delta: text.clone(),
        },
        LlmEvent::ToolInputEnd {
            id: call_id.to_owned(),
            text,
        },
        LlmEvent::ToolCall {
            id: call_id.to_owned(),
            name: name.to_owned(),
            input,
        },
        LlmEvent::Finish {
            reason: "tool_calls".to_owned(),
            usage: usage(),
        },
    ]
}

pub(crate) struct ScriptModel {
    scripts: Mutex<VecDeque<Vec<LlmEvent>>>,
}

impl ScriptModel {
    pub(crate) fn new(scripts: Vec<Vec<LlmEvent>>) -> Self {
        Self {
            scripts: Mutex::new(scripts.into()),
        }
    }
}

pub(crate) fn expectation() -> Value {
    json!({
        "why": "exercise the observer ladder",
        "expect_seconds": 1,
        "intervene_after_seconds": 3
    })
}

impl ModelClient for ScriptModel {
    fn stream(
        &self,
        _request: LlmRequest,
    ) -> BoxFuture<'static, Result<LlmStream, escape_llm::LlmError>> {
        let events = self
            .scripts
            .lock()
            .expect("scripts")
            .pop_front()
            .unwrap_or_default();
        Box::pin(async move { Ok(stream::iter(events).boxed()) })
    }
}

pub(crate) struct HangingProvider {
    pub(crate) started: Arc<tokio::sync::Notify>,
}

impl escape_runtime::ToolProvider for HangingProvider {
    fn tools(&self, _session: &escape_types::SessionInfo, _agent: &str) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(HangTool {
            started: Arc::clone(&self.started),
        })]
    }
}

struct HangTool {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl Tool for HangTool {
    fn name(&self) -> &'static str {
        "hang_probe"
    }
    fn description(&self) -> &'static str {
        "hang until cancelled"
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"expectation": {"type": "object"}}})
    }
    async fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        self.started.notify_one();
        futures_util::future::pending().await
    }
}

pub(crate) struct FailingProvider;

struct FailingTool;

#[async_trait::async_trait]
impl Tool for FailingTool {
    fn name(&self) -> &'static str {
        "write_probe"
    }
    fn description(&self) -> &'static str {
        "fail deterministically"
    }
    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"expectation": {"type": "object"}}})
    }
    async fn execute(&self, _ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        Err(ToolError::new("write_probe failed"))
    }
}

impl escape_runtime::ToolProvider for FailingProvider {
    fn tools(&self, _session: &escape_types::SessionInfo, _agent: &str) -> Vec<Arc<dyn Tool>> {
        vec![Arc::new(FailingTool)]
    }
}

/// All inbox and transcript rows of one kind (observer/synthetic/etc.).
pub(crate) async fn rows_of_kind(
    store: &escape_store::Store,
    session: &str,
    kind: &str,
) -> Vec<Value> {
    let mut rows = store.list_inbox(session).await.expect("inbox");
    // Promoted `observer`/`peer` inbox rows materialize as wire kind
    // `"synthetic"`, so their transcript lookup must include that kind too.
    let mut kinds = vec![kind.to_owned()];
    if matches!(kind, "observer" | "peer") {
        kinds.push("synthetic".to_owned());
    }
    for transcript_kind in kinds {
        let page = store
            .list_messages(MessageQuery {
                session_id: session.to_owned(),
                limit: 200,
                order: Order::Asc,
                cursor: None,
                kind: Some(transcript_kind),
            })
            .await
            .expect("messages");
        rows.extend(page.items);
    }
    rows
}

pub(crate) async fn wait_for_repair_row(
    store: &escape_store::Store,
    session: &str,
    repair: &str,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        for row in rows_of_kind(store, session, "observer").await {
            let payload = row.get("payload").unwrap_or(&row);
            if payload.pointer("/metadata/repair").and_then(Value::as_str) == Some(repair) {
                return row;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for observer repair row {repair:?} in {session}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
