//! Shared scripted model, event sink, prompt helpers and repair verdict builder
//! for the fault-injection suite. No network, no keys, deterministic ordering.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use escape_llm::{FailureKind, LlmError, LlmEvent, LlmRequest, LlmStream, Usage};
use escape_runtime::{ModelClient, PermissionAsk, PermissionDecision, PermissionHandler};
use escape_types::EventEnvelope;
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};

pub(crate) const CATALOG: &str = r#"{
  "test": {
    "id": "test",
    "name": "Test Provider",
    "env": ["TEST_API_KEY"],
    "models": {
      "alpha": {
        "id": "alpha",
        "type": "chat",
        "name": "Alpha",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "temperature": true},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {
          "chat-completions": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
          }
        }
      },
      "beta": {
        "id": "beta",
        "type": "chat",
        "name": "Beta",
        "release_date": "2025-01-03",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "temperature": true},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {
          "chat-completions": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
          }
        }
      }
    }
  }
}"#;

#[derive(Clone)]
pub(crate) enum Script {
    Events(Vec<LlmEvent>),
    /// Classified pre-stream provider failure (`FailureKind::RateLimit`, ...).
    Failure {
        kind: FailureKind,
        message: String,
    },
    /// Typed HTTP failure mirroring `FakeProvider::Script::{RetryAfterOnce, Error}`.
    Http {
        status: u16,
        message: String,
        retry_after_ms: Option<u64>,
    },
}

pub(crate) struct ScriptedModel {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<LlmRequest>>,
    calls: AtomicUsize,
}

impl ScriptedModel {
    pub(crate) fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub(crate) fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl ModelClient for ScriptedModel {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        self.requests.lock().expect("requests").push(request);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let script = self
            .scripts
            .lock()
            .expect("scripts")
            .pop_front()
            .unwrap_or_else(|| Script::Events(Vec::new()));
        Box::pin(async move {
            match script {
                Script::Events(events) => Ok(stream::iter(events).boxed()),
                Script::Failure { kind, message } => Err(LlmError::Failure { kind, message }),
                Script::Http {
                    status,
                    message,
                    retry_after_ms,
                } => Err(LlmError::Http {
                    status,
                    message,
                    retry_after_ms,
                }),
            }
        })
    }
}

pub(crate) fn usage() -> Usage {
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

pub(crate) fn text_script(text: &str) -> Script {
    Script::Events(text_events(text))
}

pub(crate) fn expectation() -> Value {
    json!({
        "why": "fault-injection scenario tool call",
        "expect_seconds": 5,
        "intervene_after_seconds": 7
    })
}

pub(crate) fn tool_events(name: &str, call_id: &str, input: Value) -> Vec<LlmEvent> {
    let text = input.to_string();
    vec![
        LlmEvent::StepStart,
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

pub(crate) fn tool_script(call_id: &str, input: Value) -> Script {
    named_tool_script("read", call_id, input)
}

pub(crate) fn named_tool_script(name: &str, call_id: &str, input: Value) -> Script {
    Script::Events(tool_events(name, call_id, input))
}

pub(crate) fn request_text(request: &LlmRequest) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(escape_llm::ContentPart::as_text)
        .collect::<Vec<_>>()
        .join("\n")
}

pub(crate) fn request_contains(request: &LlmRequest, needle: &str) -> bool {
    request_text(request).contains(needle)
}

pub(crate) fn request_tool_names(request: &LlmRequest) -> Vec<&str> {
    request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect()
}

#[derive(Clone, Default)]
pub(crate) struct TestSink {
    pub(crate) events: Arc<Mutex<Vec<EventEnvelope>>>,
}

impl escape_runtime::EventSink for TestSink {
    fn publish(&self, event: EventEnvelope) {
        self.events.lock().expect("events").push(event);
    }
}

impl TestSink {
    pub(crate) fn kinds(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("events")
            .iter()
            .map(|event| event.kind.clone())
            .collect()
    }

    pub(crate) fn has(&self, kind: &str) -> bool {
        self.events
            .lock()
            .expect("events")
            .iter()
            .any(|event| event.kind == kind)
    }

    pub(crate) fn count(&self, kind: &str) -> usize {
        self.events
            .lock()
            .expect("events")
            .iter()
            .filter(|event| event.kind == kind)
            .count()
    }

    pub(crate) fn data(&self, kind: &str) -> Vec<Value> {
        self.events
            .lock()
            .expect("events")
            .iter()
            .filter(|event| event.kind == kind)
            .map(|event| event.data.clone())
            .collect()
    }
}

pub(crate) struct AllowAll;

impl PermissionHandler for AllowAll {
    fn resolve(&self, _request: PermissionAsk) -> BoxFuture<'static, PermissionDecision> {
        Box::pin(async { PermissionDecision::Allow })
    }
}

pub(crate) fn path(value: &std::path::Path) -> String {
    value.to_string_lossy().into_owned()
}

pub(crate) use crate::observer_support::*;

pub(crate) async fn wait_for<F, Fut>(label: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        if check().await {
            return;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "timed out waiting for {label}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(15)).await;
    }
}
