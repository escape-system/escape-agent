use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use escape_llm::{LlmError, LlmEvent, LlmMessage, LlmRequest, LlmStream};
use escape_observer::{ObserverConfig, ObserverError, ObserverModel};
use escape_runtime::ModelClient;
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};

#[derive(Clone)]
pub(crate) enum Script {
    Events(Vec<LlmEvent>),
    HangAfter(Vec<LlmEvent>),
    /// Signals `entered` when the provider call starts and holds the response
    /// until `release`, so a test can admit input mid-step.
    Gated {
        events: Vec<LlmEvent>,
        gate: Arc<Gate>,
    },
}

#[derive(Default)]
pub(crate) struct Gate {
    entered: tokio::sync::Notify,
    release: tokio::sync::Notify,
}

impl Gate {
    /// Waits until the provider call holding this gate starts.
    pub(crate) async fn wait_entered(&self) {
        self.entered.notified().await;
    }

    pub(crate) fn release(&self) {
        self.release.notify_one();
    }
}

pub(crate) struct ScriptedModel {
    scripts: Mutex<VecDeque<Script>>,
    calls: AtomicUsize,
    requests: Mutex<Vec<Vec<LlmMessage>>>,
}

impl ScriptedModel {
    pub(crate) fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub(crate) fn requests(&self) -> Vec<Vec<LlmMessage>> {
        self.requests.lock().expect("requests").clone()
    }
}

impl ModelClient for ScriptedModel {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.requests
            .lock()
            .expect("requests")
            .push(request.messages);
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
                Script::Gated { events, gate } => {
                    gate.entered.notify_one();
                    gate.release.notified().await;
                    Ok(stream::iter(events).boxed())
                }
            }
        })
    }
}

/// Scripted observer judge: records calls and returns the queued verdict text.
///
/// The observer is wired end-to-end, so a verdict that reaches the engine is
/// applied by the runtime exactly as in production (a `repost` becomes a
/// synthetic message and a new execution). A test asserts `calls() == 0` to
/// prove the engine's user-stop guard short-circuited before the judge.
pub(crate) struct ScriptedObserverModel {
    verdicts: Mutex<VecDeque<String>>,
    calls: AtomicUsize,
}

impl ScriptedObserverModel {
    pub(crate) fn new(verdicts: Vec<String>) -> Arc<Self> {
        Arc::new(Self {
            verdicts: Mutex::new(verdicts.into()),
            calls: AtomicUsize::new(0),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ObserverModel for ScriptedObserverModel {
    fn judge<'a>(
        &'a self,
        _input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> BoxFuture<'a, Result<String, ObserverError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self
            .verdicts
            .lock()
            .expect("verdicts")
            .pop_front()
            .unwrap_or_else(|| r#"{"action":"none","reason":"script exhausted"}"#.to_owned());
        Box::pin(async move { Ok(next) })
    }
}
