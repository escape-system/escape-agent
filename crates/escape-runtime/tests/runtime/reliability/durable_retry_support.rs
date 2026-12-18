//! Shared fixtures for the durable provider-retry tests: job events that both
//! persist changed job snapshots (like the production host bridge) and deliver
//! `runtime:*` prompt wakeups, plus job/server assertion helpers.

use std::sync::{Arc, OnceLock};

use escape_jobs::{Job, JobConfig, JobEvents, JobService};
use escape_runtime::Runtime;
use escape_store::{Delivery, NewInbox, Store};
use serde_json::{Value, json};

use crate::mission_recovery_helpers::{OkRunner, StoreJobSource, TestClock, wait_for};
use crate::support::*;

#[derive(Debug, Default)]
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

pub(crate) fn make_persisting_service(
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

pub(crate) async fn restore_persisting_service(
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
        .expect("restore job service"),
    )
}

pub(crate) struct StoredRetryJob<'a> {
    pub(crate) id: &'a str,
    pub(crate) session: &'a str,
    pub(crate) cwd: &'a std::path::Path,
    pub(crate) queued_ms: i64,
    pub(crate) run_at_ms: i64,
    pub(crate) attempt: u32,
    pub(crate) metadata: Option<Value>,
}

pub(crate) fn stored_retry_job(input: StoredRetryJob<'_>) -> Job {
    let StoredRetryJob {
        id,
        session,
        cwd,
        queued_ms,
        run_at_ms,
        attempt,
        metadata,
    } = input;
    Job {
        id: id.to_owned(),
        kind: escape_jobs::JobKind::Prompt,
        lane: "prompt".to_owned(),
        command: String::new(),
        cwd: cwd.to_path_buf(),
        priority: 50,
        owner_session: Some(session.to_owned()),
        notify_session_id: Some(session.to_owned()),
        notify_on_finish: false,
        prompt: Some(format!(
            "[Auto-Retry #{attempt}/4] Transient provider failure recovered."
        )),
        reason: Some(format!("Auto-retry #{attempt} after HTTP 429")),
        label: Some("runtime:auto_retry".to_owned()),
        state: escape_jobs::JobState::Scheduled { run_at_ms },
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: Some(escape_jobs::JobScheduleSpec {
            delay_ms: Some(10_000),
            ..escape_jobs::JobScheduleSpec::default()
        }),
        run_count: 0,
        queued_ms,
        started_ms: None,
        finished_ms: None,
        output_path: None,
        tree_rev: None,
        subscribers: Vec::new(),
        metadata,
    }
}

pub(crate) fn is_live_auto_retry(job: &Job) -> bool {
    job.kind == escape_jobs::JobKind::Prompt
        && job.label.as_deref() == Some("runtime:auto_retry")
        && !job.state.is_terminal()
}

pub(crate) fn live_retry_jobs(jobs: &[Job]) -> Vec<&Job> {
    jobs.iter().filter(|job| is_live_auto_retry(job)).collect()
}

pub(crate) fn retry_metadata(job: &Job) -> &Value {
    &job.metadata.as_ref().expect("retry job metadata")["retry"]
}

pub(crate) fn rate_limit_429() -> Script {
    Script::Failure {
        kind: escape_llm::FailureKind::RateLimit,
        message: "HTTP 429 Too Many Requests".to_owned(),
    }
}

pub(crate) async fn has_assistant_text(harness: &Harness, needle: &str) -> bool {
    harness.messages().await.iter().any(|message| {
        message.get("type").and_then(Value::as_str) == Some("assistant")
            && message
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|parts| {
                    parts.iter().any(|part| {
                        part.get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|text| text.contains(needle))
                    })
                })
    })
}

pub(crate) async fn stored_job_state(store: &Store, job_id: &str) -> Option<String> {
    let rows = store.jobs_all().await.ok()?;
    rows.into_iter()
        .find(|row| row.get("id").and_then(Value::as_str) == Some(job_id))
        .and_then(|row| {
            row.pointer("/state/state")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
}

pub(crate) async fn wait_for_stored_job_state(store: &Store, job_id: &str, expected: &str) {
    wait_for(&format!("stored job {job_id} state {expected}"), || async {
        stored_job_state(store, job_id).await.as_deref() == Some(expected)
    })
    .await;
}
