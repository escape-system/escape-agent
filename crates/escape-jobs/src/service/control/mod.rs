//! Conveyor supervisor controls: hold, release, merge, split, reorder, and wakeups.

mod merge_split;

use crate::error::JobError;
use crate::types::{Job, JobKind, JobState, RestartWakeup};

impl super::JobService {
    /// Pops all pending post-restart wakeups gathered during [`Self::restore`].
    pub async fn take_restart_wakeups(&self) -> Vec<RestartWakeup> {
        let mut state = self.inner.state.lock().await;
        std::mem::take(&mut state.pending_wakeups)
    }

    /// Suppresses automatic finish notifications (used when a caller collected output inline).
    pub async fn suppress_notification(&self, id: &str) {
        let updated = {
            let mut state = self.inner.state.lock().await;
            let Ok(target_id) = super::resolve_merged_target(&state, id) else {
                return;
            };
            state.jobs.get_mut(&target_id).map(|entry| {
                for sid in entry
                    .job
                    .notify_session_id
                    .iter()
                    .chain(entry.job.owner_session.iter())
                    .chain(entry.job.subscribers.iter())
                {
                    entry.suppressed_sessions.insert(sid.clone());
                }
                entry.job.notify_on_finish = false;
                entry.job.subscribers.clear();
                let snapshot = entry.job.clone();
                entry.sender.send_replace(snapshot.clone());
                snapshot
            })
        };
        if let Some(job) = updated {
            self.inner.events.updated_silent(&job);
        }
    }

    /// Suppresses finish notifications only for `session_id`, preserving other
    /// foremen/subscribers waiting on the same job.
    pub async fn suppress_notification_for(&self, id: &str, session_id: &str) {
        if session_id.is_empty() {
            return;
        }
        let updated = {
            let mut state = self.inner.state.lock().await;
            let Ok(target_id) = super::resolve_merged_target(&state, id) else {
                return;
            };
            state.jobs.get_mut(&target_id).map(|entry| {
                entry.suppressed_sessions.insert(session_id.to_owned());
                entry.job.subscribers.retain(|sub| sub != session_id);
                let next_target = entry
                    .job
                    .subscribers
                    .iter()
                    .find(|sid| !entry.suppressed_sessions.contains(*sid))
                    .cloned()
                    .or_else(|| {
                        entry
                            .job
                            .owner_session
                            .as_ref()
                            .filter(|sid| !entry.suppressed_sessions.contains(*sid))
                            .cloned()
                    });
                if entry.job.notify_session_id.as_deref() == Some(session_id) {
                    if let Some(next_sub) = next_target {
                        entry.job.notify_session_id = Some(next_sub);
                    } else {
                        entry.job.notify_on_finish = false;
                    }
                } else if entry
                    .job
                    .notify_session_id
                    .as_ref()
                    .is_none_or(|sid| entry.suppressed_sessions.contains(sid))
                    && next_target.is_none()
                {
                    entry.job.notify_on_finish = false;
                }
                let snapshot = entry.job.clone();
                entry.sender.send_replace(snapshot.clone());
                snapshot
            })
        };
        if let Some(job) = updated {
            self.inner.events.updated_silent(&job);
        }
    }

    /// Returns whether finish notifications for `id` (following `Merged` chains)
    /// are suppressed for `session_id`.
    pub async fn is_job_suppressed_for(&self, id: &str, session_id: &str) -> bool {
        let state = self.inner.state.lock().await;
        let Ok(target_id) = super::resolve_merged_target(&state, id) else {
            return false;
        };
        let Some(entry) = state.jobs.get(&target_id) else {
            return false;
        };
        !entry.job.notify_on_finish || entry.suppressed_sessions.contains(session_id)
    }

    /// Pauses a queued, scheduled, or waiting job into [`JobState::Held`].
    pub async fn hold(&self, id: &str) -> Result<Job, JobError> {
        let job = {
            let mut state = self.inner.state.lock().await;
            let entry = state
                .jobs
                .get_mut(id)
                .ok_or_else(|| JobError::UnknownJob(id.to_owned()))?;
            if !matches!(
                entry.job.state,
                JobState::Queued | JobState::Scheduled { .. } | JobState::WaitingDep { .. }
            ) {
                return Err(JobError::InvalidState {
                    id: id.to_owned(),
                    action: "hold".to_owned(),
                    state: entry.job.state.label().to_owned(),
                });
            }
            let lane_name = entry.job.lane.clone();
            entry.job.state = JobState::Held;
            entry.coalesce = None;
            let snapshot = entry.job.clone();
            entry.sender.send_replace(snapshot.clone());
            if let Some(lane) = state.lanes.get_mut(&lane_name) {
                lane.queue.retain(|q| q.id != id);
            }
            snapshot
        };
        self.inner.events.changed(&job);
        Ok(job)
    }

    /// Releases a [`JobState::Held`] job back onto its lane/scheduler.
    pub async fn release(&self, id: &str) -> Result<Job, JobError> {
        enum ReleaseNext {
            Queue(String, bool),
            Scheduled,
            Restart,
            Prompt(u32, i64),
        }

        let now = self.inner.clock.now_ms();
        let (job, next) = {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return Err(JobError::Shutdown);
            }
            let deps_list = state
                .jobs
                .get(id)
                .map(|e| e.job.depends_on.clone())
                .ok_or_else(|| JobError::UnknownJob(id.to_owned()))?;
            let unresolved = super::enqueue::validate_dependencies(&state, &deps_list)?;
            let (kind, lane, priority, sequence, schedule, current_state) = {
                let entry = state.jobs.get(id).expect("checked above");
                (
                    entry.job.kind,
                    entry.job.lane.clone(),
                    entry.job.priority,
                    entry.sequence,
                    entry.job.schedule.clone(),
                    entry.job.state.label().to_owned(),
                )
            };
            if current_state != "held" {
                return Err(JobError::InvalidState {
                    id: id.to_owned(),
                    action: "release".to_owned(),
                    state: current_state,
                });
            }

            if !unresolved.is_empty() {
                let entry = state.jobs.get_mut(id).expect("checked above");
                entry.job.state = JobState::WaitingDep {
                    depends_on: unresolved,
                };
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                (snap, ReleaseNext::Scheduled)
            } else if let Some(spec) = schedule {
                let due = crate::cron::initial_due_ms(&spec, now)?;
                let entry = state.jobs.get_mut(id).expect("checked above");
                entry.job.state = JobState::Scheduled { run_at_ms: due };
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                self.inner.ensure_timer_started(&mut state);
                (snap, ReleaseNext::Scheduled)
            } else if kind == JobKind::Restart {
                let entry = state.jobs.get_mut(id).expect("checked above");
                entry.job.state = JobState::PendingRestart;
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                (snap, ReleaseNext::Restart)
            } else if kind == JobKind::Prompt {
                let entry = state.jobs.get_mut(id).expect("checked above");
                entry.job.run_count += 1;
                entry.job.state = JobState::Succeeded { exit: 0 };
                entry.job.finished_ms = Some(now);
                let run_count = entry.job.run_count;
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                (snap, ReleaseNext::Prompt(run_count, now))
            } else {
                let start = self.inner.queue_runnable_job(
                    &mut state,
                    id.to_owned(),
                    &lane,
                    priority,
                    sequence,
                )?;
                let entry = state.jobs.get_mut(id).expect("checked above");
                entry.job.state = JobState::Queued;
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                (snap, ReleaseNext::Queue(lane, start))
            }
        };

        self.inner.events.changed(&job);
        match next {
            ReleaseNext::Queue(lane, start) => {
                self.inner.launch_or_wake_lane(&lane, start).await;
            }
            ReleaseNext::Restart => self.trigger_pending_restart(&job.id).await?,
            ReleaseNext::Prompt(run, due) => {
                super::emit_prompt_due(&self.inner.events, &job, run, due).await;
            }
            ReleaseNext::Scheduled => {
                if matches!(job.state, JobState::Scheduled { run_at_ms } if run_at_ms <= now) {
                    self.tick_due().await;
                }
            }
        }
        Ok(job)
    }

    /// Reorders a queued, held, or scheduled job's priority on the conveyor belt.
    pub async fn reorder(&self, id: &str, priority: i32) -> Result<(), JobError> {
        let changed = {
            let mut state = self.inner.state.lock().await;
            let entry = state
                .jobs
                .get_mut(id)
                .ok_or_else(|| JobError::UnknownJob(id.to_owned()))?;
            if !matches!(
                entry.job.state,
                JobState::Queued
                    | JobState::Held
                    | JobState::Scheduled { .. }
                    | JobState::WaitingDep { .. }
            ) {
                return Err(JobError::NotQueued { id: id.to_owned() });
            }
            let lane_name = entry.job.lane.clone();
            let sequence = entry.sequence;
            let is_queued = matches!(entry.job.state, JobState::Queued);
            entry.job.priority = priority;
            let job = entry.job.clone();
            entry.sender.send_replace(job.clone());
            if is_queued && let Some(lane_state) = state.lanes.get_mut(&lane_name) {
                lane_state.queue.retain(|q| q.id != id);
                Self::push_queued(&mut lane_state.queue, priority, sequence, id.to_owned());
                lane_state.notify.notify_one();
            }
            job
        };
        self.inner.events.changed(&changed);
        Ok(())
    }
}
