use std::path::PathBuf;
use std::sync::{
    Arc,
    atomic::{AtomicI64, Ordering},
};

use escape_jobs::{
    BoxFuture, Clock, JobConfig, JobEvents, JobKind, JobRecord, JobRunner, JobService, JobSource,
    JobState, NewJob, RestoreError, RunnerResult,
};

#[derive(Debug, Default)]
struct SeqClock(AtomicI64);

impl Clock for SeqClock {
    fn now_ms(&self) -> i64 {
        self.0.fetch_add(10, Ordering::SeqCst) + 1_000
    }
    fn mono_ms(&self) -> i64 {
        self.now_ms()
    }
}

#[derive(Debug, Default)]
struct QuietEvents;

impl JobEvents for QuietEvents {
    fn changed(&self, _job: &escape_jobs::Job) {}
}

struct OkRunner;

impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a escape_jobs::Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

struct StaticSource(Vec<JobRecord>);

impl JobSource for StaticSource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        let rows = self.0.clone();
        Box::pin(async move { Ok(rows) })
    }
}

fn new_cmd(cmd: &str) -> NewJob {
    NewJob {
        kind: JobKind::Command,
        command: cmd.to_owned(),
        cwd: PathBuf::from("."),
        priority: 0,
        owner_session: None,
        notify_session_id: None,
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        tree_rev: None,
        depends_on: Vec::new(),
        hold: false,
        schedule: None,
    }
}

#[tokio::test]
async fn restore_skips_preexisting_terminal_records_and_clear_terminal_removes_finished_jobs() {
    let old_terminal = JobRecord {
        id: "tkt_42".to_owned(),
        kind: JobKind::Command,
        lane: "cargo".to_owned(),
        command: "cargo test".to_owned(),
        cwd: PathBuf::from("/repo"),
        priority: 0,
        owner_session: None,
        notify_session_id: None,
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        state: JobState::Succeeded { exit: 0 },
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: 500,
        started_ms: Some(510),
        finished_ms: Some(520),
        output_path: None,
        subscribers: Vec::new(),
        metadata: None,
    };

    let svc = JobService::restore(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(QuietEvents),
        Arc::new(SeqClock::default()),
        Arc::new(StaticSource(vec![old_terminal])),
    )
    .await
    .expect("restore");

    assert!(svc.jobs(None, true).await.is_empty());

    let id = svc
        .enqueue("default".to_owned(), new_cmd("echo hi"))
        .await
        .expect("enqueue");
    assert_eq!(id, "job_43");
    let _ = svc
        .wait(&id, std::time::Duration::from_secs(2))
        .await
        .expect("wait");
    assert_eq!(svc.terminal_count(None).await, 1);

    let cleared = svc.clear_terminal(None).await;
    assert_eq!(cleared, 1);
    assert_eq!(svc.terminal_count(None).await, 0);
    assert!(svc.jobs(None, true).await.is_empty());
}
