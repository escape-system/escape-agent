//! Durable job/conveyor fixtures for the fault-injection suite: deterministic
//! clock, persisted job snapshots, prompt wakeups and retry job builders.

use std::path::Path;
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};

use escape_jobs::{
    BoxFuture, Clock, Job, JobConfig, JobEvents, JobKind, JobRecord, JobRunner, JobScheduleSpec,
    JobService, JobSource, JobState, RestoreError, RunnerResult,
};
use escape_runtime::Runtime;
use escape_store::{Delivery, NewInbox, Store};
use serde_json::{Value, json};

pub(crate) struct OkRunner;

impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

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

#[derive(Default)]
pub(crate) struct PersistingWakeEvents {
    store: OnceLock<Arc<Store>>,
    runtime: OnceLock<Runtime>,
}

impl PersistingWakeEvents {
    pub(crate) fn attach(&self, store: &Arc<Store>, runtime: &Runtime) {
        let _ = self.store.set(Arc::clone(store));
        let _ = self.runtime.set(runtime.clone());
    }
}

impl JobEvents for PersistingWakeEvents {
    fn changed(&self, job: &Job) {
        let Some(store) = self.store.get().cloned() else {
            return;
        };
        let Ok(value) = serde_json::to_value(job) else {
            return;
        };
        if let Ok(handle) = tokio::runtime::Handle::try_current() {
            handle.spawn(async move {
                let _ = store.save_job(&value).await;
            });
        }
    }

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

pub(crate) fn make_service(
    events: Arc<PersistingWakeEvents>,
    clock: Arc<TestClock>,
) -> Arc<JobService> {
    Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        events,
        clock,
    ))
}

pub(crate) async fn restore_service(
    store: Arc<Store>,
    events: Arc<PersistingWakeEvents>,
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

pub(crate) fn stored_job(
    id: &str,
    kind: JobKind,
    state: JobState,
    session: &str,
    cwd: &Path,
    now: i64,
) -> Job {
    Job {
        id: id.to_owned(),
        kind,
        lane: if kind == JobKind::Prompt {
            "prompt".to_owned()
        } else {
            "default".to_owned()
        },
        command: if kind == JobKind::Command {
            format!("echo {id}")
        } else {
            String::new()
        },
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

pub(crate) fn stored_retry_job(
    id: &str,
    session: &str,
    cwd: &Path,
    queued_ms: i64,
    run_at_ms: i64,
    attempt: u32,
) -> Job {
    let mut job = stored_job(
        id,
        JobKind::Prompt,
        JobState::Scheduled { run_at_ms },
        session,
        cwd,
        queued_ms,
    );
    job.priority = 50;
    job.prompt = Some(format!(
        "[Auto-Retry #{attempt}/4] Transient provider failure recovered."
    ));
    job.reason = Some(format!("Auto-retry #{attempt} after HTTP 429"));
    job.label = Some("runtime:auto_retry".to_owned());
    job.schedule = Some(JobScheduleSpec {
        delay_ms: Some(10_000),
        ..JobScheduleSpec::default()
    });
    job.metadata = Some(json!({
        "retry": {
            "attempt": attempt,
            "maxAttempts": 4,
            "atMs": run_at_ms,
            "message": "HTTP 429 Too Many Requests"
        }
    }));
    job
}

pub(crate) fn live_retry_jobs(jobs: &[Job]) -> Vec<&Job> {
    jobs.iter()
        .filter(|job| {
            job.kind == JobKind::Prompt
                && job.label.as_deref() == Some("runtime:auto_retry")
                && !job.state.is_terminal()
        })
        .collect()
}

pub(crate) fn retry_metadata(job: &Job) -> &Value {
    &job.metadata.as_ref().expect("retry job metadata")["retry"]
}
