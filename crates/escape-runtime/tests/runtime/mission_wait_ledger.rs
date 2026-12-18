//! Wait Manager transition mirroring into the mission ledger:
//! `wait.registered`, `wait.detached`, `wait.background_requested` and
//! `wait.settled` rows (`docs/34` §4.2.2, §5.1.1).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRunner, JobService, RunnerResult, SystemClock,
};
use escape_store::MissionEventRow;
use escape_types::WaitStatus;
use serde_json::json;

use crate::support::*;

struct GateRunner {
    started: AtomicUsize,
    release: tokio::sync::Semaphore,
}

impl GateRunner {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            started: AtomicUsize::new(0),
            release: tokio::sync::Semaphore::new(0),
        })
    }
}

impl JobRunner for GateRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let _permit = self.release.acquire().await.expect("released");
            RunnerResult::success()
        })
    }
}

#[derive(Default)]
struct NoopEvents;

impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

async fn events(store: &escape_store::Store, mission_id: &str) -> Vec<MissionEventRow> {
    store
        .mission_events(mission_id, 0, 200)
        .await
        .expect("mission events")
}

async fn wait_until<F, Fut>(what: &str, mut check: F) -> Vec<MissionEventRow>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Option<Vec<MissionEventRow>>>,
{
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn has_kind(events: &[MissionEventRow], kind: &str) -> bool {
    events.iter().any(|event| event.kind == kind)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn wait_transitions_and_background_request_mirror_into_ledger() {
    let mut harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_wait_ledger",
                json!({
                    "command": "echo mission-wait",
                    "lane": "mission-wait",
                    "timeout": 60_000,
                    "expectation": expectation(),
                }),
            ),
            text_script("continued after detach"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runner = GateRunner::new();
    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        runner.clone() as Arc<dyn JobRunner>,
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ));
    harness.runtime = harness.runtime.clone().with_jobs(Arc::clone(&jobs));
    let session = harness.session.clone();
    harness.enqueue("run a foreground shell build").await;
    harness.runtime.notify(&session).await.expect("notify");

    let deadline = Instant::now() + Duration::from_secs(10);
    let waits = loop {
        let waits = harness.runtime.waits_snapshot(&session);
        if !waits.is_empty() {
            break waits;
        }
        assert!(
            Instant::now() < deadline,
            "foreground wait never registered"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    assert_eq!(waits.len(), 1);
    assert_eq!(waits[0].status, WaitStatus::Foreground);
    let wait_id = waits[0].id.as_str().to_owned();

    let mission = harness
        .store
        .active_mission(&session)
        .await
        .expect("query")
        .expect("mission exists");
    let ledger = wait_until("wait.registered", || async {
        let rows = events(&harness.store, &mission.id).await;
        has_kind(&rows, "wait.registered").then_some(rows)
    })
    .await;
    let registered = ledger
        .iter()
        .find(|event| event.kind == "wait.registered")
        .expect("registered row");
    assert_eq!(registered.data["sessionID"], session);
    assert_eq!(registered.data["wait"]["id"], wait_id);
    assert_eq!(registered.data["wait"]["status"], "foreground");
    assert_eq!(registered.data["wait"]["kind"], "shell");
    assert_eq!(registered.session_id.as_deref(), Some(session.as_str()));

    // First detach transitions the wait and records the background request.
    assert!(
        harness
            .runtime
            .request_background(&session)
            .expect("detach")
    );
    let ledger = wait_until("wait.detached", || async {
        let rows = events(&harness.store, &mission.id).await;
        (has_kind(&rows, "wait.detached") && has_kind(&rows, "wait.background_requested"))
            .then_some(rows)
    })
    .await;
    let detached = ledger
        .iter()
        .find(|event| event.kind == "wait.detached")
        .expect("detached row");
    assert_eq!(detached.data["wait"]["id"], wait_id);
    assert_eq!(detached.data["wait"]["status"], "detached");
    assert!(detached.data["wait"].get("detached").is_some());
    let background = ledger
        .iter()
        .find(|event| event.kind == "wait.background_requested")
        .expect("background request row");
    assert_eq!(background.data["sessionID"], session);
    assert_eq!(background.data["detachedWaitIDs"], json!([wait_id]));
    assert_eq!(background.data["noop"], false);

    let detached_session = harness.runtime.waits_snapshot(&session);
    assert_eq!(detached_session.len(), 1);
    assert_eq!(detached_session[0].status, WaitStatus::Detached);

    // Repeated detach is a no-op that records noop with empty ids.
    assert!(!harness.runtime.request_background(&session).expect("noop"));
    let ledger = wait_until("noop background request", || async {
        let rows = events(&harness.store, &mission.id).await;
        let count = rows
            .iter()
            .filter(|event| event.kind == "wait.background_requested")
            .count();
        (count >= 2).then_some(rows)
    })
    .await;
    let noop = ledger
        .iter()
        .rfind(|event| event.kind == "wait.background_requested")
        .expect("noop row");
    assert_eq!(noop.data["noop"], true);
    assert_eq!(noop.data["detachedWaitIDs"], json!([]));

    // The job continues and completes; the wait settles in the ledger.
    runner.release.add_permits(1);
    let ledger = wait_until("wait.settled", || async {
        let rows = events(&harness.store, &mission.id).await;
        has_kind(&rows, "wait.settled").then_some(rows)
    })
    .await;
    let settled = ledger
        .iter()
        .find(|event| event.kind == "wait.settled")
        .expect("settled row");
    assert_eq!(settled.data["wait"]["id"], wait_id);
    assert_eq!(settled.data["wait"]["status"], "completed");
    assert!(settled.data["wait"].get("settled").is_some());
    harness
        .runtime
        .wait_idle(&session, Duration::from_secs(10))
        .await
        .expect("turn settles after detach");
    for (index, event) in ledger.iter().enumerate() {
        assert_eq!(event.seq, i64::try_from(index + 1).unwrap());
    }
    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("turn.settle checkpoint");
    assert_eq!(checkpoint.trigger, "turn.settle");
    assert!(checkpoint.state.is_object());
    jobs.shutdown().await;
}
