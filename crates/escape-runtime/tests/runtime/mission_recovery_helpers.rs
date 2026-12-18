//! Shared fixtures for mission crash-recovery tests: a persisted job service,
//! a deterministic clock, durable prompt wakeups and polling helpers.

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use escape_jobs::{
    BoxFuture, Clock, Job, JobConfig, JobEvents, JobKind, JobRecord, JobRunner, JobService,
    JobSource, JobState, RestoreError, RunnerResult,
};
use escape_runtime::Runtime;
use escape_store::{Delivery, NewInbox, Store};
use serde_json::json;

use crate::support::*;

#[derive(Debug, Default)]
pub(crate) struct OkRunner;

impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

#[derive(Debug)]
pub(crate) struct TestClock(AtomicI64);

impl TestClock {
    pub(crate) fn new(now: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(now)))
    }

    pub(crate) fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Job events fixture mirroring the production `BusJobEvents::prompt_due`
/// behavior: a fired `runtime:*` prompt becomes a durable synthetic inbox row
/// with deterministic id `msg_{job}_{run}` and wakes the session.
#[derive(Debug, Default)]
pub(crate) struct PromptWakeEvents {
    store: OnceLock<Arc<Store>>,
    runtime: OnceLock<Runtime>,
}

impl PromptWakeEvents {
    pub(crate) fn attach(&self, store: &Arc<Store>, runtime: &Runtime) {
        let _ = self.store.set(Arc::clone(store));
        let _ = self.runtime.set(runtime.clone());
    }
}

impl JobEvents for PromptWakeEvents {
    fn changed(&self, _job: &Job) {}

    fn prompt_due(&self, job: &Job, run_number: u32, due_ms: i64) {
        let Some(session) = job
            .notify_session_id
            .clone()
            .or_else(|| job.owner_session.clone())
        else {
            return;
        };
        let Some(prompt) = job
            .prompt
            .clone()
            .filter(|prompt| !prompt.trim().is_empty())
        else {
            return;
        };
        let (Some(store), Some(runtime)) = (self.store.get().cloned(), self.runtime.get().cloned())
        else {
            return;
        };
        let job_id = job.id.clone();
        let source = job
            .label
            .clone()
            .unwrap_or_else(|| "runtime:wakeup".to_owned());
        tokio::spawn(async move {
            let _ = store
                .enqueue(NewInbox {
                    id: format!("msg_{job_id}_{run_number}"),
                    session_id: session.clone(),
                    kind: "synthetic".to_owned(),
                    payload: json!({
                        "text": prompt,
                        "metadata": {
                            "source": source,
                            "jobID": job_id,
                            "runNumber": run_number,
                        },
                        "time": { "created": due_ms },
                    }),
                    delivery: Delivery::Queue,
                })
                .await;
            let _ = runtime.notify(&session).await;
        });
    }
}

#[derive(Debug, Clone)]
pub(crate) struct StoreJobSource {
    pub(crate) store: Arc<Store>,
}

impl JobSource for StoreJobSource {
    fn load(&self) -> BoxFuture<'_, Result<Vec<JobRecord>, RestoreError>> {
        Box::pin(async move {
            let rows = self
                .store
                .jobs_all()
                .await
                .map_err(|error| RestoreError::Source(error.to_string()))?;
            rows.iter()
                .map(|row| {
                    serde_json::from_value(row.clone())
                        .map_err(|error| RestoreError::Source(error.to_string()))
                })
                .collect()
        })
    }
}

pub(crate) fn make_job_service(
    events: Arc<PromptWakeEvents>,
    clock: Arc<TestClock>,
) -> Arc<JobService> {
    Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        events,
        clock,
    ))
}

pub(crate) async fn restore_job_service(
    store: Arc<Store>,
    events: Arc<PromptWakeEvents>,
    clock: Arc<TestClock>,
) -> Arc<JobService> {
    Arc::new(
        JobService::restore(
            JobConfig::default(),
            Arc::new(OkRunner),
            events,
            clock,
            Arc::new(StoreJobSource { store }),
        )
        .await
        .expect("job service restore"),
    )
}

pub(crate) async fn wait_for<F, Fut>(label: &str, mut check: F)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        if check().await {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {label}");
        tokio::time::sleep(POLL).await;
    }
}

pub(crate) fn stored_job(
    id: &str,
    command: &str,
    state: JobState,
    session: &str,
    cwd: &Path,
    now: i64,
) -> Job {
    Job {
        id: id.to_owned(),
        kind: JobKind::Command,
        lane: "default".to_owned(),
        command: command.to_owned(),
        cwd: cwd.to_path_buf(),
        priority: 0,
        owner_session: Some(session.to_owned()),
        notify_session_id: Some(session.to_owned()),
        notify_on_finish: false,
        prompt: None,
        reason: None,
        label: None,
        state,
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: now,
        started_ms: None,
        finished_ms: None,
        output_path: None,
        tree_rev: None,
        subscribers: Vec::new(),
        metadata: None,
    }
}
