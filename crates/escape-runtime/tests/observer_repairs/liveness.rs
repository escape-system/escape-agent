//! Progress heartbeats: streaming deltas, job output and throttling.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_jobs::{JobConfig, JobEvents, JobKind, JobService, NewJob, SystemClock};
use escape_observer::FlightStrip;

use crate::fixtures::{ScriptModel, TestClock, text_events};
use crate::support::{HangingModel, Harness, ROOT, enqueue_user};

fn running_strip(clock: &TestClock) -> FlightStrip {
    FlightStrip {
        id: escape_types::ObservationId::new().into_inner(),
        root_id: ROOT.to_owned(),
        session_id: ROOT.to_owned(),
        agent: "engineer".to_owned(),
        tool_call_id: "call_heartbeat".to_owned(),
        tool: "shell".to_owned(),
        why: "long build".to_owned(),
        expect_s: 1,
        intervene_s: 3,
        started_ms: escape_types::now_millis(),
        started_mono_ms: Some(clock.now_mono()),
        ..FlightStrip::default()
    }
}

#[tokio::test]
async fn model_delta_heartbeat_refreshes_the_running_strip_and_is_throttled() {
    let clock = TestClock::new();
    let harness = Harness::with_clock_model(
        serde_json::json!({}),
        Arc::new(ScriptModel::new(vec![text_events("hello")])),
        clock.clone(),
    )
    .await;
    harness.engine.observe_start(running_strip(&clock));
    clock.advance(10_000);
    assert!(
        harness
            .engine
            .registry()
            .strip("call_heartbeat")
            .expect("strip")
            .progress_elapsed_mono_ms(clock.now_mono())
            >= 10_000
    );

    enqueue_user(&harness, ROOT, "go").await;
    harness.runtime.notify(ROOT).await.expect("notify");
    harness
        .runtime
        .wait_idle(ROOT, Duration::from_secs(10))
        .await
        .expect("idle");

    let strip = harness
        .engine
        .registry()
        .strip("call_heartbeat")
        .expect("strip");
    assert_eq!(
        strip.last_progress_ms,
        Some(clock.now_mono()),
        "the model delta must refresh the running strip through the observer"
    );
    assert!(
        strip.progress_elapsed_mono_ms(clock.now_mono()) < 3_000,
        "progress resets the overdue window"
    );

    // Same source within one real second is throttled -> no second engine tick.
    let refreshed = strip.last_progress_ms;
    clock.advance(5_000);
    harness.runtime.note_progress(ROOT, None);
    let after_first = harness
        .engine
        .registry()
        .strip("call_heartbeat")
        .expect("strip")
        .last_progress_ms;
    assert_eq!(after_first, Some(clock.now_mono()));
    assert_ne!(after_first, refreshed);
    clock.advance(5_000);
    harness.runtime.note_progress(ROOT, None);
    let after_second = harness
        .engine
        .registry()
        .strip("call_heartbeat")
        .expect("strip")
        .last_progress_ms;
    assert_eq!(
        after_second, after_first,
        "heartbeat within 1s of the same source must be throttled"
    );
}

struct NoopEvents;

impl JobEvents for NoopEvents {
    fn changed(&self, _job: &escape_jobs::Job) {}
}

#[tokio::test]
async fn job_output_writes_refresh_the_owner_session_progress() {
    let clock = TestClock::new();
    let harness =
        Harness::with_clock_model(serde_json::json!({}), Arc::new(HangingModel), clock.clone())
            .await;
    harness.engine.observe_start(running_strip(&clock));
    clock.advance(5_000);

    let runner = Arc::new(escape_runtime::ProcessJobRunner::unbound());
    runner.bind_context(
        Arc::clone(&harness.config.config),
        Arc::clone(&harness.store),
    );
    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        runner.clone(),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ));
    runner.bind(jobs.as_ref());
    let _runtime = harness.runtime.clone().with_jobs(Arc::clone(&jobs));
    #[cfg(windows)]
    let command = "Write-Output start; Start-Sleep -Milliseconds 700; Write-Output done".to_owned();
    #[cfg(not(windows))]
    let command = "echo start; sleep 0.7; echo done".to_owned();
    let job_id = jobs
        .enqueue(
            "default".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command,
                cwd: harness.work.clone(),
                priority: 0,
                owner_session: Some(ROOT.to_owned()),
                notify_session_id: Some(ROOT.to_owned()),
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: None,
            },
        )
        .await
        .expect("enqueue");

    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let strip = harness
            .engine
            .registry()
            .strip("call_heartbeat")
            .expect("strip");
        if strip.last_progress_ms == Some(clock.now_mono()) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for job output heartbeat; strip={strip:?}"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let _ = jobs.wait(&job_id, Duration::from_secs(5)).await;
    jobs.shutdown().await;
}
