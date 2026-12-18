//! Test doubles for the runtime integration tests: the scripted model client,
//! the recording event sink, permission handlers and the fake scribe.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use escape_llm::{FailureKind, LlmError, LlmEvent, LlmRequest, LlmStream};
use escape_runtime::{
    EventSink, ModelClient, PermissionAsk, PermissionDecision, PermissionHandler, ScribeError,
    ScribeFuture, ScribeModel,
};
use escape_types::EventEnvelope;
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::Value;

#[derive(Clone)]
pub(crate) enum Script {
    Events(Vec<LlmEvent>),
    HangAfter(Vec<LlmEvent>),
    Delayed {
        events: Vec<LlmEvent>,
        delay: Duration,
    },
    /// Fail the request with a *classifiable* provider error before any event is
    /// streamed. `stream` returns `Err(LlmError::Failure { .. })`, which is the
    /// only shape `turn/stream.rs` may advance `models.chain` on — an empty
    /// event stream must not be used to emulate this.
    Failure {
        kind: FailureKind,
        message: String,
    },
}

pub(crate) struct ScriptedModel {
    pub(crate) scripts: Mutex<VecDeque<Script>>,
    pub(crate) requests: Mutex<Vec<LlmRequest>>,
    pub(crate) calls: AtomicUsize,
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
                Script::HangAfter(events) => Ok(stream::iter(events)
                    .chain(stream::pending::<LlmEvent>())
                    .boxed()),
                Script::Delayed { events, delay } => {
                    tokio::time::sleep(delay).await;
                    Ok(stream::iter(events).boxed())
                }
                // A classifiable failure, not an empty stream: `turn/stream.rs`
                // advances `models.chain` only on `LlmError::Failure`.
                Script::Failure { kind, message } => Err(LlmError::Failure { kind, message }),
            }
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct TestSink {
    pub(crate) events: Arc<Mutex<Vec<EventEnvelope>>>,
}

impl EventSink for TestSink {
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

pub(crate) struct DenyAll;

impl PermissionHandler for DenyAll {
    fn resolve(&self, _request: PermissionAsk) -> BoxFuture<'static, PermissionDecision> {
        Box::pin(async {
            PermissionDecision::Deny {
                message: "no tools for you".to_owned(),
            }
        })
    }
}

/// Allows everything except `read`, which stays pending forever so a test can
/// observe whether the runtime drops the ask when the session is interrupted.
#[derive(Default)]
pub(crate) struct PendingReadAsk {
    pub(crate) pending: Arc<AtomicUsize>,
    pub(crate) dropped: Arc<AtomicUsize>,
}

pub(crate) struct PendingAskGuard {
    pub(crate) pending: Arc<AtomicUsize>,
    pub(crate) dropped: Arc<AtomicUsize>,
}

impl Drop for PendingAskGuard {
    fn drop(&mut self) {
        self.pending.fetch_sub(1, Ordering::SeqCst);
        self.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

impl PendingReadAsk {
    pub(crate) fn pending(&self) -> usize {
        self.pending.load(Ordering::SeqCst)
    }

    pub(crate) fn dropped(&self) -> usize {
        self.dropped.load(Ordering::SeqCst)
    }
}

impl PermissionHandler for PendingReadAsk {
    fn resolve(&self, request: PermissionAsk) -> BoxFuture<'static, PermissionDecision> {
        if request.action != "read" {
            return Box::pin(async { PermissionDecision::Allow });
        }
        self.pending.fetch_add(1, Ordering::SeqCst);
        let guard = PendingAskGuard {
            pending: Arc::clone(&self.pending),
            dropped: Arc::clone(&self.dropped),
        };
        Box::pin(async move {
            let _guard = guard;
            std::future::pending::<PermissionDecision>().await
        })
    }
}

pub(crate) struct FakeScribe {
    pub(crate) response: String,
    pub(crate) prompts: Mutex<Vec<String>>,
}

impl FakeScribe {
    pub(crate) fn new(response: impl Into<String>) -> Arc<Self> {
        Arc::new(Self {
            response: response.into(),
            prompts: Mutex::new(Vec::new()),
        })
    }
}

impl ScribeModel for FakeScribe {
    fn complete<'a>(&'a self, prompt: &'a str) -> ScribeFuture<'a, Result<String, ScribeError>> {
        self.prompts
            .lock()
            .expect("prompts")
            .push(prompt.to_owned());
        let response = self.response.clone();
        Box::pin(async move { Ok(response) })
    }
}
