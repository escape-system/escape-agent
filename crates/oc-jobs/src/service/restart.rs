//! Self-restart checkpoint persistence and host shutdown trigger.

use crate::error::JobError;
use crate::types::{Job, JobKind, JobScheduleSpec, JobState, NewJob, RestartRequest};

impl super::JobService {
    /// Submits a durable self-restart job (`pending_restart` immediately or gated
    /// behind `delay_ms` / `depends_on`), persisting synchronously before invoking
    /// the host restart hook.
    pub async fn request_restart(&self, req: RestartRequest) -> Result<Job, JobError> {
        let schedule = req
            .delay_ms
            .filter(|&d| d > 0)
            .map(|delay| JobScheduleSpec {
                delay_ms: Some(delay),
                ..Default::default()
            });
        let notify_sid = req.session_id.clone();
        let new = NewJob {
            kind: JobKind::Restart,
            command: String::new(),
            cwd: req.cwd,
            priority: i32::MAX,
            owner_session: req.session_id,
            notify_session_id: notify_sid,
            notify_on_finish: true,
            prompt: req.resume_prompt,
            reason: req.reason,
            label: Some("self-restart".to_owned()),
            tree_rev: None,
            depends_on: req.depends_on,
            hold: false,
            schedule,
        };
        let id = self.enqueue("restart".to_owned(), new).await?;
        let job = self.job(&id).await.ok_or(JobError::UnknownJob(id))?;
        Ok(job)
    }

    pub(super) async fn trigger_pending_restart(&self, id: &str) -> Result<(), JobError> {
        let job = self
            .job(id)
            .await
            .ok_or_else(|| JobError::UnknownJob(id.to_owned()))?;
        if !matches!(job.state, JobState::PendingRestart) {
            return Ok(());
        }
        self.inner
            .events
            .persist_sync(&job)
            .await
            .map_err(JobError::RestartFailed)?;
        if let Some(hook) = self.inner.restart_hook() {
            hook.request_restart(&job)
                .await
                .map_err(JobError::RestartFailed)?;
        }
        Ok(())
    }
}
