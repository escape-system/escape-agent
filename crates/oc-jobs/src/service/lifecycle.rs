//! Cancellation and shutdown across all conveyor states.

use std::sync::Arc;

use crate::error::JobError;
use crate::types::{Job, JobState};

impl super::JobService {
    /// Cancels a non-terminal job (removing queued/held/scheduled/waiting items or
    /// signalling running cancellation tokens). Returns `false` if already terminal.
    pub async fn cancel(&self, id: &str) -> Result<bool, JobError> {
        let (changed, token) = {
            let mut state = self.inner.state.lock().await;
            let now = self.inner.clock.now_ms();
            let Some(entry) = state.jobs.get_mut(id) else {
                return Err(JobError::UnknownJob(id.to_owned()));
            };
            if entry.job.state.is_terminal() {
                return Ok(false);
            }
            let was_queued = matches!(entry.job.state, JobState::Queued);
            let lane_name = entry.job.lane.clone();
            entry.job.state = JobState::Cancelled;
            entry.job.finished_ms = Some(now);
            let job = entry.job.clone();
            let token = entry.cancel.clone();
            entry.sender.send_replace(job.clone());
            if was_queued && let Some(lane) = state.lanes.get_mut(&lane_name) {
                lane.queue.retain(|q| q.id != id);
                lane.notify.notify_one();
            }
            self.inner.tokens.remove(id);
            super::jobs::prune_terminal_excess(&mut state, super::jobs::IN_MEMORY_TERMINAL_CAP);
            (job, token)
        };
        token.cancel();
        self.inner.events.changed(&changed);
        Arc::clone(&self.inner).resolve_dependents(id, false).await;
        Ok(true)
    }

    /// Marks a job failed with `message` (including a restored already-failed
    /// job whose message still needs the recovery reason). Used by deploy
    /// crash recovery so the job state and message match the recovered run.
    pub async fn fail_job(&self, id: &str, message: impl Into<String>) -> Result<Job, JobError> {
        let message = message.into();
        let changed = {
            let mut state = self.inner.state.lock().await;
            let now = self.inner.clock.now_ms();
            let Some(entry) = state.jobs.get_mut(id) else {
                return Err(JobError::UnknownJob(id.to_owned()));
            };
            if matches!(
                entry.job.state,
                JobState::Succeeded { .. } | JobState::Cancelled | JobState::Merged { .. }
            ) {
                return Ok(entry.job.clone());
            }
            let was_queued = matches!(entry.job.state, JobState::Queued);
            let lane_name = entry.job.lane.clone();
            entry.job.state = JobState::Failed { exit: -1, message };
            if entry.job.started_ms.is_none() {
                entry.job.started_ms = Some(now);
            }
            entry.job.finished_ms = Some(now);
            let job = entry.job.clone();
            let cancel = entry.cancel.clone();
            entry.sender.send_replace(job.clone());
            if was_queued && let Some(lane) = state.lanes.get_mut(&lane_name) {
                lane.queue.retain(|q| q.id != id);
                lane.notify.notify_one();
            }
            self.inner.tokens.remove(id);
            cancel.cancel();
            super::jobs::prune_terminal_excess(&mut state, super::jobs::IN_MEMORY_TERMINAL_CAP);
            job
        };
        self.inner.events.changed(&changed);
        Arc::clone(&self.inner).resolve_dependents(id, false).await;
        Ok(changed)
    }

    /// Cancels every non-terminal job (except `PendingRestart`, which stays
    /// checkpointed for boot wakeup!) and stops all dispatchers.
    pub async fn shutdown(&self) {
        let changed = {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return;
            }
            state.shutdown = true;
            let now = self.inner.clock.now_ms();
            for lane in state.lanes.values_mut() {
                lane.queue.clear();
                lane.semaphore.close();
                lane.notify.notify_one();
            }
            let mut changed = Vec::new();
            for entry in state.jobs.values_mut() {
                if !entry.job.state.is_terminal()
                    && !matches!(entry.job.state, JobState::PendingRestart)
                {
                    entry.job.state = JobState::Cancelled;
                    entry.job.finished_ms = Some(now);
                    entry.cancel.cancel();
                    entry.sender.send_replace(entry.job.clone());
                    changed.push(entry.job.clone());
                }
            }
            changed
        };
        self.inner.scheduler_notify.notify_waiters();
        for job in changed {
            self.inner.events.changed(&job);
        }
    }
}
