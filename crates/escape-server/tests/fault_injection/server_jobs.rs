//! Job runner/event doubles for the HTTP fault harness.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use escape_jobs::{Job, JobEvents, JobRunner, RunnerResult};
use escape_store::{Delivery, NewInbox, Store};
use futures_util::future::BoxFuture;
use serde_json::json;

pub(crate) struct HoldRunner {
    pub(crate) started: AtomicUsize,
    marker: &'static str,
    release: tokio::sync::Semaphore,
}

impl HoldRunner {
    pub(crate) fn new(marker: &'static str) -> Arc<Self> {
        Arc::new(Self {
            started: AtomicUsize::new(0),
            marker,
            release: tokio::sync::Semaphore::new(0),
        })
    }

    pub(crate) fn release(&self, permits: usize) {
        self.release.add_permits(permits);
    }
}

impl JobRunner for HoldRunner {
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        if job.command.contains(self.marker) {
            self.started.fetch_add(1, Ordering::SeqCst);
            Box::pin(async move {
                let _permit = self.release.acquire().await.expect("test releases job");
                RunnerResult::success()
            })
        } else {
            Box::pin(async move { RunnerResult::success() })
        }
    }
}

pub(crate) struct NotifyJobEvents {
    pub(crate) store: Arc<Store>,
}

impl JobEvents for NotifyJobEvents {
    fn changed(&self, job: &Job) {
        if !job.notify_on_finish
            || !matches!(
                job.state,
                escape_jobs::JobState::Succeeded { .. }
                    | escape_jobs::JobState::Failed { .. }
                    | escape_jobs::JobState::Cancelled
            )
        {
            return;
        }
        let Some(session) = job.notify_session_id.clone() else {
            return;
        };
        let body = format!(
            "<job-completed id=\"{}\" status=\"{}\"></job-completed>",
            job.id,
            job.state.label()
        );
        let store = Arc::clone(&self.store);
        let job_id = job.id.clone();
        tokio::spawn(async move {
            let _ = store
                .enqueue(NewInbox {
                    id: format!("msg_job_{job_id}_{session}"),
                    session_id: session,
                    kind: "user".to_owned(),
                    payload: json!({"text": body, "time": {"created": escape_types::now_millis()}}),
                    delivery: Delivery::Queue,
                })
                .await;
        });
    }
}
