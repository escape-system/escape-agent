//! Boot restore of persisted jobs, restarts, timers, and dependencies.

use std::collections::HashSet;
use std::sync::Arc;

use escape_observer::Clock;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;

use crate::config::JobConfig;
use crate::error::RestoreError;
use crate::types::{Job, JobRecord, JobState, RestartWakeup};

use super::{JobEntry, JobEvents, JobRunner, JobService, JobSource, LaneState, Queued};

fn replay_order(left: &JobRecord, right: &JobRecord) -> std::cmp::Ordering {
    left.queued_ms
        .cmp(&right.queued_ms)
        .then_with(|| id_suffix(&left.id).cmp(&id_suffix(&right.id)))
        .then_with(|| left.id.cmp(&right.id))
}

pub(super) fn id_suffix(id: &str) -> Option<u64> {
    id.strip_prefix("job_")
        .or_else(|| id.strip_prefix("tkt_"))?
        .parse()
        .ok()
}

fn restored_job(record: JobRecord, now_ms: i64) -> (Job, Option<RestartWakeup>, bool) {
    let JobRecord {
        id,
        kind,
        lane,
        command,
        cwd,
        priority,
        owner_session,
        notify_session_id,
        notify_on_finish,
        prompt,
        reason,
        label,
        state,
        depends_on,
        parent_job_id,
        merged_into,
        merged_from,
        schedule,
        run_count,
        queued_ms,
        started_ms,
        finished_ms,
        output_path,
        subscribers,
        metadata,
    } = record;

    let mut wakeup = None;
    let (state, finished_ms, publish) = match state {
        JobState::PendingRestart => {
            wakeup = Some(RestartWakeup {
                job_id: id.clone(),
                notify_session_id: notify_session_id.clone().or_else(|| owner_session.clone()),
                resume_prompt: prompt.clone(),
                reason: reason.clone(),
                requested_ms: queued_ms,
                boot_ms: now_ms,
                downtime_ms: (now_ms - queued_ms).max(0),
            });
            (JobState::Succeeded { exit: 0 }, Some(now_ms), true)
        }
        JobState::Running => (
            JobState::Failed {
                exit: -1,
                message: "job runner was interrupted by a restart".to_owned(),
            },
            Some(now_ms),
            true,
        ),
        JobState::Queued => (JobState::Queued, finished_ms, true),
        JobState::Held => (JobState::Held, finished_ms, false),
        JobState::Scheduled { run_at_ms } => {
            (JobState::Scheduled { run_at_ms }, finished_ms, false)
        }
        JobState::WaitingDep { depends_on: deps } => (
            JobState::WaitingDep { depends_on: deps },
            finished_ms,
            false,
        ),
        terminal => (terminal, finished_ms, false),
    };

    (
        Job {
            id,
            kind,
            lane,
            command,
            cwd,
            priority,
            owner_session,
            notify_session_id,
            notify_on_finish,
            prompt,
            reason,
            label,
            state,
            depends_on,
            parent_job_id,
            merged_into,
            merged_from,
            schedule,
            run_count,
            queued_ms,
            started_ms,
            finished_ms,
            output_path,
            tree_rev: None,
            subscribers,
            metadata,
        },
        wakeup,
        publish,
    )
}

impl JobService {
    /// Restores queued, held, scheduled, dependency-waiting, terminal, and
    /// `PendingRestart` jobs from durable storage.
    pub async fn restore(
        config: JobConfig,
        runner: Arc<dyn JobRunner>,
        events: Arc<dyn JobEvents>,
        clock: Arc<dyn Clock>,
        source: Arc<dyn JobSource>,
    ) -> Result<Self, RestoreError> {
        let mut records = source.load().await?;
        records.sort_by(replay_order);
        let next_id = records
            .iter()
            .filter_map(|record| id_suffix(&record.id))
            .max()
            .unwrap_or(0);
        let service = Self::assemble(config, runner, events, clock, next_id);
        service.replay(records).await?;
        Ok(service)
    }

    async fn replay(&self, records: Vec<JobRecord>) -> Result<(), RestoreError> {
        let mut restored = Vec::new();
        let mut needs_timer = false;
        let mut settled_for_deps: Vec<(String, bool)> = Vec::new();
        let active_dep_targets: HashSet<String> = records
            .iter()
            .filter_map(|r| match &r.state {
                JobState::WaitingDep { depends_on } => Some(depends_on.iter().cloned()),
                _ => None,
            })
            .flatten()
            .collect();
        {
            let mut state = self.inner.state.lock().await;
            let now = self.inner.clock.now_ms();
            for record in records {
                if state.jobs.contains_key(&record.id) {
                    continue;
                }
                let (job, wakeup, publish) = restored_job(record, now);
                if !publish && job.state.is_terminal() && !active_dep_targets.contains(&job.id) {
                    // Pre-existing terminal history only contributes to `next_id`
                    // and does not refill the live lane queue after a restart.
                    continue;
                }
                if let Some(w) = wakeup {
                    state.pending_wakeups.push(w);
                }
                let id = job.id.clone();
                let seq = state.sequence;
                state.sequence += 1;
                let cancel = CancellationToken::new();
                if !job.state.is_terminal() {
                    self.inner.tokens.insert(&id, cancel.clone());
                }
                if matches!(job.state, JobState::Queued) {
                    let concurrency = self.inner.config.concurrency_for(&job.lane);
                    let lane_state = state
                        .lanes
                        .entry(job.lane.clone())
                        .or_insert_with(|| LaneState::new(concurrency));
                    lane_state.queue.push(Queued {
                        priority: job.priority,
                        sequence: seq,
                        id: id.clone(),
                    });
                } else if matches!(job.state, JobState::Scheduled { .. }) {
                    needs_timer = true;
                } else if matches!(job.state, JobState::Succeeded { .. })
                    && (publish || active_dep_targets.contains(&id))
                {
                    settled_for_deps.push((id.clone(), true));
                } else if matches!(job.state, JobState::Failed { .. } | JobState::Cancelled)
                    && (publish || active_dep_targets.contains(&id))
                {
                    settled_for_deps.push((id.clone(), false));
                }
                let (sender, _rx) = watch::channel(job.clone());
                if publish {
                    restored.push(job.clone());
                }
                state.jobs.insert(
                    id,
                    JobEntry {
                        job,
                        sender,
                        cancel,
                        sequence: seq,
                        coalesce: None,
                    },
                );
            }
            if needs_timer {
                self.inner.ensure_timer_started(&mut state);
            }
        }
        for job in restored {
            self.inner.events.changed(&job);
        }
        for (id, ok) in settled_for_deps {
            Arc::clone(&self.inner).resolve_dependents(&id, ok).await;
        }
        self.inner.resume_dispatchers().await;
        Ok(())
    }
}
