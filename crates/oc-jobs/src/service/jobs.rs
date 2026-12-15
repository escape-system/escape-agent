//! Conveyor status queries, filtering, subscriber detach, and waits.

use std::time::Duration;

use crate::error::JobError;
use crate::types::{Job, JobKind, JobState, LaneStatus};

use super::{lane_status_snapshot, timeout_error};

impl super::JobService {
    /// Returns per-lane concurrency and depth snapshot.
    pub async fn status(&self, lane: Option<&str>) -> Vec<LaneStatus> {
        let state = self.inner.state.lock().await;
        lane_status_snapshot(&self.inner.config, &state, lane)
    }

    /// Returns a snapshot of one job.
    pub async fn job(&self, id: &str) -> Option<Job> {
        self.inner
            .state
            .lock()
            .await
            .jobs
            .get(id)
            .map(|entry| entry.job.clone())
    }

    /// Lists jobs ordered running -> queued -> held -> scheduled/waiting -> terminal.
    pub async fn jobs(&self, lane: Option<&str>, include_terminal: bool) -> Vec<Job> {
        const TERMINAL_CAP: usize = 50;
        let state = self.inner.state.lock().await;
        let mut active = Vec::new();
        let mut terminal = Vec::new();
        for entry in state.jobs.values() {
            let job = &entry.job;
            if let Some(target_lane) = lane
                && job.lane != target_lane
            {
                continue;
            }
            if job.state.is_terminal() {
                if include_terminal {
                    terminal.push((entry.sequence, job.clone()));
                }
            } else {
                active.push((entry.sequence, job.clone()));
            }
        }
        active.sort_by(|(seq_a, a), (seq_b, b)| {
            let rank = |s: &JobState| match s {
                JobState::Running | JobState::PendingRestart => 0u8,
                JobState::Queued => 1u8,
                JobState::Held => 2u8,
                JobState::WaitingDep { .. } => 3u8,
                JobState::Scheduled { .. } => 4u8,
                _ => 5u8,
            };
            rank(&a.state)
                .cmp(&rank(&b.state))
                .then_with(|| b.priority.cmp(&a.priority))
                .then_with(|| seq_a.cmp(seq_b))
        });
        let mut out: Vec<Job> = active.into_iter().map(|(_, job)| job).collect();
        if include_terminal {
            terminal.sort_by(|(seq_a, a), (seq_b, b)| {
                b.finished_ms
                    .cmp(&a.finished_ms)
                    .then_with(|| seq_b.cmp(seq_a))
            });
            terminal.truncate(TERMINAL_CAP);
            out.extend(terminal.into_iter().map(|(_, job)| job));
        }
        out
    }

    /// Drops one session's interest in a coalesced command job (chasing merges).
    pub async fn unsubscribe(&self, id: &str, session: &str) -> Result<bool, JobError> {
        let cancelled = {
            let mut state = self.inner.state.lock().await;
            let mut target = id.to_owned();
            while let Some(entry) = state.jobs.get(&target) {
                if let JobState::Merged { target_id } = &entry.job.state {
                    target.clone_from(target_id);
                } else {
                    break;
                }
            }
            let Some(entry) = state.jobs.get_mut(&target) else {
                return Err(JobError::UnknownJob(target));
            };
            if entry.job.state.is_terminal() {
                return Ok(false);
            }
            entry.job.subscribers.retain(|known| known != session);
            if entry.job.owner_session.as_deref() == Some(session) {
                entry.job.owner_session = None;
            }
            if entry.job.notify_session_id.as_deref() == Some(session) {
                entry.job.notify_session_id = entry.job.owner_session.clone();
            }
            if entry.job.owner_session.is_some()
                || !entry.job.subscribers.is_empty()
                || entry.job.kind != JobKind::Command
            {
                return Ok(true);
            }
            let now = self.inner.clock.now_ms();
            let was_queued = matches!(entry.job.state, JobState::Queued);
            let lane_name = entry.job.lane.clone();
            entry.job.state = JobState::Cancelled;
            entry.job.finished_ms = Some(now);
            let snap = entry.job.clone();
            let cancel = entry.cancel.clone();
            entry.sender.send_replace(snap.clone());
            if was_queued && let Some(lane) = state.lanes.get_mut(&lane_name) {
                lane.queue.retain(|q| q.id != target);
                lane.notify.notify_one();
            }
            self.inner.tokens.remove(&target);
            (snap, cancel)
        };
        cancelled.1.cancel();
        self.inner.events.changed(&cancelled.0);
        Ok(false)
    }

    /// Waits for a job to finish; transparently follows `Merged { target_id }`.
    pub async fn wait(&self, id: &str, timeout: Duration) -> Result<Job, JobError> {
        let started = tokio::time::Instant::now();
        let mut target_id = id.to_owned();
        loop {
            let mut receiver = {
                let state = self.inner.state.lock().await;
                let Some(entry) = state.jobs.get(&target_id) else {
                    return Err(JobError::UnknownJob(target_id));
                };
                entry.sender.subscribe()
            };
            loop {
                let job = receiver.borrow_and_update().clone();
                if let JobState::Merged {
                    target_id: merged_to,
                } = &job.state
                {
                    target_id = merged_to.clone();
                    break;
                }
                if job.state.is_terminal() {
                    return Ok(job);
                }
                let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
                    return Err(timeout_error(&target_id, timeout));
                };
                if remaining.is_zero() {
                    return Err(timeout_error(&target_id, timeout));
                }
                match tokio::time::timeout(remaining, receiver.changed()).await {
                    Ok(Ok(())) => {}
                    Ok(Err(_)) => return Ok(receiver.borrow().clone()),
                    Err(_) => return Err(timeout_error(&target_id, timeout)),
                }
            }
        }
    }
}
