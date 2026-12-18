//! Shared fixtures for the reliability regression tests: job-service harness
//! wiring, manual retry clock, prompt-wake job events, and subagent watcher
//! assertions.

use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, OnceLock};

use escape_jobs::{
    BoxFuture, Clock, Job, JobConfig, JobEvents, JobRunner, JobService, RunnerResult, SystemClock,
};
use escape_runtime::Runtime;
use escape_store::{Delivery, NewInbox, Store};
use escape_tools::ToolContext;
use serde_json::{Value, json};

use crate::support::*;

#[derive(Debug, Default)]
struct NoopEvents;
impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

#[derive(Debug, Default)]
pub(super) struct OkRunner;
impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

pub(super) fn tool_ctx(harness: &Harness, session: &str) -> ToolContext {
    ToolContext {
        session_id: session.to_owned(),
        directory: harness.work.clone(),
        cwd: harness.work.clone(),
        cancel: None,
        whole_read: false,
    }
}

pub(super) fn make_job_service() -> Arc<JobService> {
    Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    ))
}

#[derive(Debug)]
pub(super) struct RetryTestClock(AtomicI64);

impl RetryTestClock {
    pub(super) fn new(now: i64) -> Arc<Self> {
        Arc::new(Self(AtomicI64::new(now)))
    }

    pub(super) fn advance(&self, ms: i64) {
        self.0.fetch_add(ms, Ordering::SeqCst);
    }
}

impl Clock for RetryTestClock {
    fn now_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }

    fn mono_ms(&self) -> i64 {
        self.0.load(Ordering::SeqCst)
    }
}

#[derive(Debug, Default)]
pub(super) struct PromptWakeEvents {
    pub(super) store: OnceLock<Arc<Store>>,
    pub(super) runtime: OnceLock<Runtime>,
}

impl JobEvents for PromptWakeEvents {
    fn changed(&self, _job: &Job) {}

    fn prompt_due(&self, job: &Job, run_number: u32, due_ms: i64) {
        let Some(sid) = job
            .notify_session_id
            .clone()
            .or_else(|| job.owner_session.clone())
        else {
            return;
        };
        let Some(prompt) = job.prompt.clone() else {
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
            .unwrap_or_else(|| "runtime:auto_retry".to_owned());
        tokio::spawn(async move {
            let _ = store
                .enqueue(NewInbox {
                    id: format!("msg_{job_id}_{run_number}"),
                    session_id: sid.clone(),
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
            let _ = runtime.notify(&sid).await;
        });
    }
}

pub(super) fn has_subagent_state(msgs: &[Value], child_id: &str, state: &str) -> bool {
    let needle = format!("state=\"{state}\"");
    msgs.iter().any(|m| {
        m.get("type").and_then(Value::as_str) == Some("synthetic")
            && m.pointer("/metadata/childID").and_then(Value::as_str) == Some(child_id)
            && m.get("text")
                .and_then(Value::as_str)
                .is_some_and(|t| t.contains(&needle))
    })
}

pub(super) async fn wait_for_completed_subagent_wake(harness: &Harness, child_id: &str) {
    let done_deadline = tokio::time::Instant::now() + EVENT_WAIT;
    loop {
        let msgs = harness.messages().await;
        assert!(
            !has_subagent_state(&msgs, child_id, "cancelled"),
            "retry watcher must never emit cancelled: {msgs:?}"
        );
        if has_subagent_state(&msgs, child_id, "completed") {
            return;
        }
        assert!(
            tokio::time::Instant::now() < done_deadline,
            "timed out waiting for <subagent state=\"completed\">: {msgs:?}"
        );
        tokio::time::sleep(POLL).await;
    }
}

pub(super) async fn wait_for_retry_scheduled(harness: &Harness, child_id: &str) {
    let retry_deadline = tokio::time::Instant::now() + EVENT_WAIT;
    while !harness
        .sink
        .data("session.retry.scheduled")
        .iter()
        .any(|d| d["sessionID"].as_str() == Some(child_id))
    {
        assert!(
            tokio::time::Instant::now() < retry_deadline,
            "child pending retry was never registered: {:?}",
            harness.sink.kinds()
        );
        tokio::time::sleep(POLL).await;
    }
}

pub(super) async fn assert_child_retrying_in_roster(
    roster: &std::sync::Arc<dyn escape_tools::Tool>,
    harness: &Harness,
    child_id: &str,
) {
    let roster_now = roster
        .execute(&tool_ctx(harness, &harness.session), json!({}))
        .await
        .expect("roster snapshot");
    let meta = roster_now.metadata.expect("roster meta");
    let child_row = meta["children"]
        .as_array()
        .expect("children array")
        .iter()
        .find(|row| row["id"].as_str() == Some(child_id))
        .expect("child row in roster");
    assert_eq!(child_row["retrying"], json!(true), "row={child_row:?}");
    assert_eq!(meta["counts"]["interrupted"], json!(1), "meta={meta:?}");
}
