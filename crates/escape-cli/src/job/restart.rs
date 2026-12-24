//! Self-restart shutdown coordinator and boot-time restart wakeups.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;

use escape_jobs::{BoxFuture, Job, JobService, RestartWakeup};
use escape_store::Delivery;
use escape_types::{EventEnvelope, EventLocation};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::delivery::deliver_session_message_with_kind;

/// Host restart hook triggered by `JobService` once `PendingRestart` is persisted.
#[derive(Debug, Clone)]
pub(crate) struct RestartCoordinator {
    shutdown: CancellationToken,
    restart_requested: Arc<AtomicBool>,
}

impl RestartCoordinator {
    pub(crate) fn new(shutdown: CancellationToken) -> Arc<Self> {
        Arc::new(Self {
            shutdown,
            restart_requested: Arc::new(AtomicBool::new(false)),
        })
    }

    pub(crate) fn was_requested(&self) -> bool {
        self.restart_requested.load(Ordering::Acquire)
    }

    /// Trigger a graceful self-restart after a staged self-update swap.
    pub(crate) fn request_update_restart(&self, delay: Duration) {
        self.restart_requested.store(true, Ordering::Release);
        let shutdown = self.shutdown.clone();
        tracing::info!("self-update restart requested; draining HTTP listeners");
        tokio::spawn(async move {
            tokio::time::sleep(delay).await;
            shutdown.cancel();
        });
    }
}

impl escape_jobs::RestartHook for RestartCoordinator {
    fn request_restart<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, Result<(), String>> {
        self.restart_requested.store(true, Ordering::Release);
        let shutdown = self.shutdown.clone();
        let job_id = job.id.clone();
        tracing::info!(job = %job_id, "self-restart requested; draining HTTP listeners");
        tokio::spawn(async move {
            // Give the in-flight HTTP/tool response time to flush cleanly.
            tokio::time::sleep(Duration::from_millis(500)).await;
            shutdown.cancel();
        });
        Box::pin(async { Ok(()) })
    }
}

/// Delivers wakeup prompts into requester sessions after a `PendingRestart` boot.
pub(crate) async fn deliver_restart_wakeups(state: &escape_server::AppState, jobs: &JobService) {
    let wakeups = jobs.take_restart_wakeups().await;
    if wakeups.is_empty() {
        return;
    }
    let Some(store) = state.store().cloned() else {
        return;
    };
    let runtime = state.runtime().cloned();
    let dir = state.directory().to_string_lossy().into_owned();
    for wakeup in wakeups {
        let session_dir = if let Some(sid) = wakeup.notify_session_id.as_deref() {
            match store.get_session(sid).await {
                Ok(Some(session)) => session
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&dir)
                    .to_owned(),
                Ok(None) => dir.clone(),
                Err(error) => {
                    tracing::warn!(session = %sid, job = %wakeup.job_id, %error, "load session directory for restart wakeup failed");
                    dir.clone()
                }
            }
        } else {
            dir.clone()
        };
        publish_restart_resumed(state, &session_dir, &wakeup);
        if let Some(sid) = wakeup.notify_session_id.as_deref() {
            let reason_attr = wakeup
                .reason
                .as_deref()
                .map(|r| format!(" reason=\"{r}\""))
                .unwrap_or_default();
            let prompt = wakeup
                .resume_prompt
                .as_deref()
                .filter(|p| !p.trim().is_empty())
                .unwrap_or("Self-restart completed cleanly. Resume where you left off.");
            let text = format!(
                "<job-restart-complete id=\"{}\" downtime_ms=\"{}\"{}>\n{prompt}\n</job-restart-complete>",
                wakeup.job_id, wakeup.downtime_ms, reason_attr
            );
            let msg_id = format!("msg_restart_{}", wakeup.job_id);
            let metadata = json!({
                "source": "job_restart",
                "jobID": wakeup.job_id,
            });
            deliver_session_message_with_kind(
                &store,
                state.bus(),
                &session_dir,
                runtime.as_ref(),
                sid,
                &msg_id,
                "synthetic",
                &text,
                Some(metadata),
                Delivery::Steer,
                None,
                wakeup.boot_ms,
            )
            .await;
        }
    }
}

fn publish_restart_resumed(state: &escape_server::AppState, dir: &str, wakeup: &RestartWakeup) {
    let mut env = EventEnvelope::now(
        "job.restart_resumed",
        serde_json::to_value(wakeup).unwrap_or(Value::Null),
    );
    env.location = Some(EventLocation {
        directory: dir.to_owned(),
    });
    let _ = state.bus().send(Arc::new(env));
}
