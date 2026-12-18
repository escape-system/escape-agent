//! Observer engine fakes and goal-store wiring for the runtime integration
//! tests.

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use escape_observer::{
    ObserverConfig, ObserverEngine, ObserverError, ObserverModel, ObserverNotice, ObserverNotifier,
    RepairExecutor, SystemClock,
};
use escape_runtime::StoreGoalStore;
use serde_json::Value;

use super::harness::Harness;

pub(crate) enum ObserverReply {
    Text(String),
    Error(String),
}

pub(crate) struct FixedObserverModel {
    pub(crate) reply: ObserverReply,
    pub(crate) calls: AtomicUsize,
    /// Every rendered observer input passed to `judge`, in call order.
    pub(crate) prompts: Mutex<Vec<String>>,
}

impl FixedObserverModel {
    pub(crate) fn text(text: &Value) -> Arc<Self> {
        Arc::new(Self {
            reply: ObserverReply::Text(text.to_string()),
            calls: AtomicUsize::new(0),
            prompts: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn error(message: &str) -> Arc<Self> {
        Arc::new(Self {
            reply: ObserverReply::Error(message.to_owned()),
            calls: AtomicUsize::new(0),
            prompts: Mutex::new(Vec::new()),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    /// Rendered input documents this model was asked to judge.
    pub(crate) fn prompts(&self) -> Vec<String> {
        self.prompts.lock().expect("prompts").clone()
    }
}

impl ObserverModel for FixedObserverModel {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> escape_observer::BoxFuture<'a, Result<String, ObserverError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.prompts.lock().expect("prompts").push(input.to_owned());
        let reply = match &self.reply {
            ObserverReply::Text(text) => Ok(text.clone()),
            ObserverReply::Error(message) => Err(ObserverError::Model(message.clone())),
        };
        Box::pin(async move { reply })
    }
}

#[derive(Default)]
pub(crate) struct RecordingNotifier {
    pub(crate) notices: Mutex<Vec<ObserverNotice>>,
}

impl ObserverNotifier for RecordingNotifier {
    fn notify(&self, event: ObserverNotice) {
        self.notices.lock().expect("notices").push(event);
    }
}

impl RecordingNotifier {
    pub(crate) fn has_unavailable(&self) -> bool {
        self.notices
            .lock()
            .expect("notices")
            .iter()
            .any(|notice| matches!(notice, ObserverNotice::Unavailable { .. }))
    }
}

pub(crate) fn observer_config() -> ObserverConfig {
    ObserverConfig {
        tick_ms: 20,
        min_interval_ms: 0,
        ..ObserverConfig::default()
    }
}

pub(crate) fn observer_engine(
    model: Arc<FixedObserverModel>,
    notifier: Arc<RecordingNotifier>,
    executor: Arc<dyn RepairExecutor>,
) -> Arc<ObserverEngine> {
    Arc::new(ObserverEngine::new(
        observer_config(),
        Arc::new(SystemClock),
        model,
        executor,
        notifier,
    ))
}

pub(crate) fn goals(harness: &Harness) -> Arc<dyn escape_observer::GoalStore> {
    Arc::new(StoreGoalStore::new(Arc::clone(&harness.store)))
}
