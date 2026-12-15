use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use oc_observer::{
    BoxFuture, Clock, FlightStrip, ObserverConfig, ObserverEngine, ObserverError, ObserverModel,
    ObserverNotice, ObserverNotifier, ObserverVerdict, RepairExecutor, RepairOutcome, TreeRow,
};

#[derive(Debug, Default)]
pub(super) struct FakeClock {
    wall: AtomicI64,
    mono: AtomicI64,
}

impl FakeClock {
    pub(super) fn set(&self, now: i64) {
        self.wall.store(now, Ordering::SeqCst);
        self.mono.store(now, Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.wall.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> i64 {
        self.mono.load(Ordering::SeqCst)
    }
}

/// A model that replays one verdict per call.
pub(super) struct ScriptedModel {
    pub(super) responses: Mutex<VecDeque<String>>,
    pub(super) calls: AtomicUsize,
}

impl ObserverModel for ScriptedModel {
    fn judge<'a>(
        &'a self,
        _input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> BoxFuture<'a, Result<String, ObserverError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let next = self
            .responses
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or_else(|| String::from(r#"{"action":"none","reason":"script exhausted"}"#));
        Box::pin(async move { Ok(next) })
    }
}

/// A host that answers exactly like the runtime does: it either confirms the
/// repair, refuses it, or reports that no answer arrived.
#[derive(Clone)]
pub(super) struct AnsweringExecutor {
    answer: Result<RepairOutcome, ObserverError>,
    calls: Arc<AtomicUsize>,
}

impl AnsweringExecutor {
    pub(super) fn accepted() -> Self {
        Self::new(Ok(RepairOutcome {
            applied: true,
            detail: Some("runtime applied it".to_owned()),
        }))
    }

    pub(super) fn refused(reason: &str) -> Self {
        Self::new(Ok(RepairOutcome {
            applied: false,
            detail: Some(reason.to_owned()),
        }))
    }

    pub(super) fn failed(reason: &str) -> Self {
        Self::new(Err(ObserverError::Executor(reason.to_owned())))
    }

    fn new(answer: Result<RepairOutcome, ObserverError>) -> Self {
        Self {
            answer,
            calls: Arc::new(AtomicUsize::new(0)),
        }
    }
}

impl RepairExecutor for AnsweringExecutor {
    fn apply<'a>(
        &'a self,
        _verdict: &'a ObserverVerdict,
    ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let answer = self.answer.clone();
        Box::pin(async move { answer })
    }
}

/// A host that never answers at all: the reply sender was dropped, or the
/// runtime task that owned the receiver is gone.
pub(super) struct MuteExecutor;

impl RepairExecutor for MuteExecutor {
    fn apply<'a>(
        &'a self,
        _verdict: &'a ObserverVerdict,
    ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        Box::pin(std::future::pending::<Result<RepairOutcome, ObserverError>>())
    }
}

/// A host that answers after a short delay, to prove `0` means "no deadline".
pub(super) struct SlowExecutor {
    pub(super) delay: std::time::Duration,
}

impl RepairExecutor for SlowExecutor {
    fn apply<'a>(
        &'a self,
        _verdict: &'a ObserverVerdict,
    ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        let delay = self.delay;
        Box::pin(async move {
            tokio::time::sleep(delay).await;
            Ok(RepairOutcome {
                applied: true,
                detail: Some("applied after a delay".to_owned()),
            })
        })
    }
}

#[derive(Default)]
pub(super) struct RecordingNotifier {
    notices: Mutex<Vec<ObserverNotice>>,
}

impl ObserverNotifier for RecordingNotifier {
    fn notify(&self, event: ObserverNotice) {
        self.notices.lock().expect("notifier lock").push(event);
    }
}

impl RecordingNotifier {
    pub(super) fn notices(&self) -> Vec<ObserverNotice> {
        self.notices.lock().expect("notifier lock").clone()
    }

    pub(super) fn repaired(&self) -> Vec<ObserverNotice> {
        self.notices()
            .into_iter()
            .filter(|notice| matches!(notice, ObserverNotice::Repaired { .. }))
            .collect()
    }

    pub(super) fn failures(&self) -> Vec<String> {
        self.notices()
            .into_iter()
            .filter_map(|notice| match notice {
                ObserverNotice::RepairFailed { reason, .. } => Some(reason),
                _ => None,
            })
            .collect()
    }

    pub(super) fn has_inspected(&self) -> bool {
        self.notices()
            .iter()
            .any(|notice| matches!(notice, ObserverNotice::Inspected { .. }))
    }
}

pub(super) fn tree() -> Vec<TreeRow> {
    vec![TreeRow {
        sid: "ses_root".to_owned(),
        parent: None,
        agent: "engineer".to_owned(),
        state: "busy".to_owned(),
        depth: 0,
        idle_reason: None,
    }]
}

pub(super) fn strip(id: &str, intervene_s: u32) -> FlightStrip {
    FlightStrip {
        id: format!("obs_{id}"),
        root_id: "ses_root".to_owned(),
        session_id: "ses_root".to_owned(),
        agent: "engineer".to_owned(),
        tool_call_id: id.to_owned(),
        tool: "shell".to_owned(),
        why: "run focused test".to_owned(),
        expect_s: 30,
        intervene_s,
        started_ms: 0,
        started_mono_ms: Some(0),
        retryable: true,
        ..FlightStrip::default()
    }
}

pub(super) fn cfg() -> ObserverConfig {
    ObserverConfig {
        min_interval_ms: 0,
        max_calls_per_min: 60,
        // `switch_model` is only valid when an escalation model is configured.
        escalation_model: Some("test/escalation".to_owned()),
        ..ObserverConfig::default()
    }
}

pub(super) struct Harness {
    pub(super) clock: Arc<FakeClock>,
    pub(super) notifier: Arc<RecordingNotifier>,
    pub(super) engine: ObserverEngine,
}

pub(super) fn harness(cfg: ObserverConfig, verdict: &str, executor: AnsweringExecutor) -> Harness {
    harness_with(cfg, verdict, Arc::new(executor))
}

pub(super) fn harness_with(
    cfg: ObserverConfig,
    verdict: &str,
    executor: Arc<dyn RepairExecutor>,
) -> Harness {
    let clock = Arc::new(FakeClock::default());
    let notifier = Arc::new(RecordingNotifier::default());
    let model = Arc::new(ScriptedModel {
        responses: Mutex::new(VecDeque::from([verdict.to_owned()])),
        calls: AtomicUsize::new(0),
    });
    let engine = ObserverEngine::new(cfg, clock.clone(), model, executor, notifier.clone());
    Harness {
        clock,
        notifier,
        engine,
    }
}

/// The catalog-unknown escalation the field report used.
pub(super) fn switch_model_unknown() -> String {
    r#"{"action":"repair","target":"ses_root",
        "reason":"the model keeps failing",
        "repair":{"kind":"switch_model","args":{"model":"ghost/missing"}}}"#
        .to_owned()
}

pub(super) fn cancel_repair() -> String {
    r#"{"action":"repair","target":"tc_1",
        "reason":"the shell is wedged",
        "repair":{"kind":"cancel_tool","args":{}}}"#
        .to_owned()
}

pub(super) fn retry_repair() -> String {
    r#"{"action":"repair","target":"tc_1",
        "reason":"the failed test can be retried",
        "repair":{"kind":"retry_tool","args":{}}}"#
        .to_owned()
}

pub(super) fn inspect_verdict() -> String {
    r#"{"action":"inspect","target":"ses_root",
        "reason":"summarize the stalled session"}"#
        .to_owned()
}
