use std::collections::VecDeque;
use std::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use escape_observer::{
    BoxFuture, Clock, FlightStrip, ObserverConfig, ObserverEngine, ObserverError, ObserverModel,
    ObserverNotice, ObserverNotifier, ObserverVerdict, RepairExecutor, RepairOutcome, TreeRow,
};

/// Wall and monotonic readings held separately so a test can move one clock
/// without moving the other (an NTP correction versus real elapsed time).
#[derive(Debug, Default)]
pub(super) struct FakeClock {
    wall: AtomicI64,
    mono: AtomicI64,
}

impl FakeClock {
    /// Move both clocks together (real time passing with no correction).
    pub(super) fn set(&self, now: i64) {
        self.wall.store(now, Ordering::SeqCst);
        self.mono.store(now, Ordering::SeqCst);
    }

    /// Move only the wall clock (an NTP correction).
    pub(super) fn set_wall(&self, now: i64) {
        self.wall.store(now, Ordering::SeqCst);
    }

    /// Move only the monotonic clock (real elapsed time).
    pub(super) fn set_mono(&self, now: i64) {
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

pub(super) struct ScriptedModel {
    responses: Mutex<VecDeque<Result<String, ObserverError>>>,
    calls: AtomicUsize,
    last_input: Mutex<Option<String>>,
}

impl ScriptedModel {
    pub(super) fn new(responses: Vec<Result<String, ObserverError>>) -> Self {
        Self {
            responses: Mutex::new(responses.into()),
            calls: AtomicUsize::new(0),
            last_input: Mutex::new(None),
        }
    }

    pub(super) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub(super) fn last_input(&self) -> Option<String> {
        self.last_input.lock().expect("input lock").clone()
    }
}

impl ObserverModel for ScriptedModel {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> BoxFuture<'a, Result<String, ObserverError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *self.last_input.lock().expect("input lock") = Some(input.to_owned());
        let next = self
            .responses
            .lock()
            .expect("script lock")
            .pop_front()
            .unwrap_or_else(|| Err(ObserverError::Model("script exhausted".to_owned())));
        Box::pin(async move { next })
    }
}

#[derive(Default)]
pub(super) struct RecordingExecutor {
    pub(super) calls: Mutex<Vec<ObserverVerdict>>,
}

impl RepairExecutor for RecordingExecutor {
    fn apply<'a>(
        &'a self,
        verdict: &'a ObserverVerdict,
    ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        self.calls
            .lock()
            .expect("executor lock")
            .push(verdict.clone());
        Box::pin(async {
            Ok(RepairOutcome {
                applied: true,
                detail: Some("recorded".to_owned()),
            })
        })
    }
}

#[derive(Default)]
pub(super) struct RecordingNotifier {
    notices: Mutex<Vec<ObserverNotice>>,
}

impl RecordingNotifier {
    pub(super) fn notices(&self) -> Vec<ObserverNotice> {
        self.notices.lock().expect("notifier lock").clone()
    }
}

impl ObserverNotifier for RecordingNotifier {
    fn notify(&self, event: ObserverNotice) {
        self.notices.lock().expect("notifier lock").push(event);
    }
}

pub(super) fn strip(id: &str, started_ms: i64, intervene_s: u32) -> FlightStrip {
    FlightStrip {
        id: format!("obs_{id}"),
        root_id: "ses_root".to_owned(),
        session_id: "ses_root".to_owned(),
        agent: "build".to_owned(),
        tool_call_id: id.to_owned(),
        tool: "shell".to_owned(),
        why: "run focused test".to_owned(),
        expect_s: 30,
        intervene_s,
        started_ms,
        // Stamped on both clocks: the harness moves them together by default.
        started_mono_ms: Some(started_ms),
        retryable: true,
        ..FlightStrip::default()
    }
}

pub(super) fn tree() -> Vec<TreeRow> {
    vec![TreeRow {
        sid: "ses_root".to_owned(),
        parent: None,
        agent: "build".to_owned(),
        state: "busy".to_owned(),
        depth: 0,
        idle_reason: None,
    }]
}

pub(super) fn tree_with(state: &str, idle_reason: Option<&str>) -> Vec<TreeRow> {
    vec![TreeRow {
        sid: "ses_root".to_owned(),
        parent: None,
        agent: "build".to_owned(),
        state: state.to_owned(),
        depth: 0,
        idle_reason: idle_reason.map(str::to_owned),
    }]
}

pub(super) struct Harness {
    pub(super) clock: Arc<FakeClock>,
    pub(super) model: Arc<ScriptedModel>,
    pub(super) executor: Arc<RecordingExecutor>,
    pub(super) notifier: Arc<RecordingNotifier>,
    pub(super) engine: ObserverEngine,
}

pub(super) fn harness(
    cfg: ObserverConfig,
    responses: Vec<Result<String, ObserverError>>,
) -> Harness {
    let clock = Arc::new(FakeClock::default());
    let model = Arc::new(ScriptedModel::new(responses));
    let executor = Arc::new(RecordingExecutor::default());
    let notifier = Arc::new(RecordingNotifier::default());
    let engine = ObserverEngine::new(
        cfg,
        clock.clone(),
        model.clone(),
        executor.clone(),
        notifier.clone(),
    );
    Harness {
        clock,
        model,
        executor,
        notifier,
        engine,
    }
}

pub(super) fn nudge() -> String {
    r#"{"action":"nudge","target":"ses_root","reason":"past the deadline",
        "message":"check the focused test"}"#
        .to_owned()
}

pub(super) fn retry_repair() -> String {
    r#"{"action":"repair","target":"tc_1","reason":"failed tool can be retried",
        "repair":{"kind":"retry_tool","args":{}}}"#
        .to_owned()
}

pub(super) fn repair_of(kind: &str, target: &str) -> String {
    format!(
        r#"{{"action":"repair","target":"{target}","reason":"ladder escalation",
            "repair":{{"kind":"{kind}","args":{{}}}}}}"#
    )
}

pub(super) fn notify_repair() -> String {
    repair_of("notify", "tc_1")
}

#[derive(Default)]
pub(super) struct FailingExecutor {
    pub(super) calls: AtomicUsize,
}

impl RepairExecutor for FailingExecutor {
    fn apply<'a>(
        &'a self,
        _verdict: &'a ObserverVerdict,
    ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async {
            Err(ObserverError::Executor(
                "cancel_tool is not supported".to_owned(),
            ))
        })
    }
}

/// A `cancel_tool` repair aimed at an explicit target, for tests whose only
/// running strip is not `tc_1`.
pub(super) fn cancel_repair_of(target: &str) -> String {
    format!(
        r#"{{"action":"repair","target":"{target}","reason":"hung roster wait",
            "repair":{{"kind":"cancel_tool","args":{{}}}}}}"#
    )
}

pub(super) fn repost_repair(target: &str) -> String {
    format!(
        r#"{{"action":"repair","target":"{target}","reason":"the session looks stalled",
            "repair":{{"kind":"repost"}}}}"#
    )
}
