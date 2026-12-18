//! Scenario 6 (part 2): a progressing build is never overdue/cancelled by the
//! observer; progress resets the intervention deadline.

use std::sync::Arc;

use escape_observer::{
    Clock, FlightStrip, ObserverConfig, ObserverEngine, ObserverError, ObserverModel,
    ObserverNotice, ObserverNotifier, RepairExecutor, RepairOutcome, StripState, TreeRow,
};
use escape_runtime::RepairChannel;
use futures_util::future::BoxFuture;
use serde_json::Value;

struct FakeClock {
    wall: std::sync::atomic::AtomicI64,
    mono: std::sync::atomic::AtomicI64,
}

impl FakeClock {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            wall: std::sync::atomic::AtomicI64::new(escape_types::now_millis()),
            mono: std::sync::atomic::AtomicI64::new(escape_observer::clock::process_mono_ms()),
        })
    }

    fn advance(&self, ms: i64) {
        self.wall.fetch_add(ms, std::sync::atomic::Ordering::SeqCst);
        self.mono.fetch_add(ms, std::sync::atomic::Ordering::SeqCst);
    }
}

impl Clock for FakeClock {
    fn now_ms(&self) -> i64 {
        self.wall.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn mono_ms(&self) -> i64 {
        self.mono.load(std::sync::atomic::Ordering::SeqCst)
    }
}

struct CountingJudge {
    calls: std::sync::atomic::AtomicUsize,
}

impl ObserverModel for CountingJudge {
    fn judge<'a>(
        &'a self,
        _input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> escape_observer::BoxFuture<'a, Result<String, ObserverError>> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Box::pin(async { Ok(r#"{"action":"none","reason":"progressing"}"#.to_owned()) })
    }
}

struct RecordingExecutor {
    calls: std::sync::Mutex<Vec<String>>,
}

impl RepairExecutor for RecordingExecutor {
    fn apply<'a>(
        &'a self,
        verdict: &'a escape_observer::ObserverVerdict,
    ) -> BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        self.calls
            .lock()
            .expect("calls")
            .push(format!("{verdict:?}"));
        Box::pin(async {
            Ok(RepairOutcome {
                applied: true,
                detail: Some("recorded".to_owned()),
            })
        })
    }
}

struct NullNotifier;

impl ObserverNotifier for NullNotifier {
    fn notify(&self, _event: ObserverNotice) {}
}

#[tokio::test]
async fn progressing_build_is_not_cancelled_by_observer() {
    let clock = FakeClock::new();
    let judge = Arc::new(CountingJudge {
        calls: std::sync::atomic::AtomicUsize::new(0),
    });
    let executor = Arc::new(RecordingExecutor {
        calls: std::sync::Mutex::new(Vec::new()),
    });
    let engine = ObserverEngine::new(
        ObserverConfig {
            tick_ms: 60_000,
            min_interval_ms: 0,
            max_calls_per_min: 100,
            stall_seconds: 120,
            ..ObserverConfig::default()
        },
        clock.clone(),
        judge.clone(),
        executor.clone(),
        Arc::new(NullNotifier),
    );
    let started = clock.mono_ms();
    let started_wall = clock.now_ms();
    engine.observe_start(FlightStrip {
        id: "obs_build".to_owned(),
        root_id: "ses_progress".to_owned(),
        session_id: "ses_progress".to_owned(),
        agent: "engineer".to_owned(),
        tool_call_id: "call_build".to_owned(),
        tool: "shell".to_owned(),
        why: "cargo build".to_owned(),
        expect_s: 30,
        intervene_s: 10,
        started_ms: started_wall,
        started_mono_ms: Some(started),
        retryable: false,
        ..FlightStrip::default()
    });
    let tree = vec![TreeRow {
        sid: "ses_progress".to_owned(),
        parent: None,
        agent: "engineer".to_owned(),
        state: "busy".to_owned(),
        depth: 0,
        idle_reason: None,
    }];
    for _ in 0..4 {
        clock.advance(9_000);
        engine.note_progress("ses_progress", Some("call_build"));
        let strip = engine.registry().strip("call_build").expect("strip");
        assert_eq!(strip.last_progress_ms, Some(clock.mono_ms()));
        assert_eq!(strip.state, StripState::Running);
        assert!(
            engine
                .tick("ses_progress", tree.clone(), None)
                .await
                .is_none(),
            "a progressing build past intervene_s must not become overdue"
        );
        assert_eq!(judge.calls.load(std::sync::atomic::Ordering::SeqCst), 0);
        assert!(executor.calls.lock().expect("calls").is_empty());
    }
    // The irrelevant import keeps RepairChannel documented as the production
    // executor used by the ladder test above.
    let _ = RepairChannel::new;
    let _: Option<Value> = None;
}
