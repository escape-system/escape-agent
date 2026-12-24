//! Conveyor job submission, scheduling, dependency validation, and coalescing.

use std::collections::HashSet;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use tokio::sync::{Notify, watch};
use tokio_util::sync::CancellationToken;

use crate::cron;
use crate::error::JobError;
use crate::types::{EnqueueResult, Job, JobId, JobKind, JobState, NewJob};

use super::coalesce::{coalesce_key, coalesced_target};
use super::{Inner, JobEntry, Queued, State};

impl Inner {
    /// Allocates a unique `job_<n>` identifier strictly above persisted suffixes.
    pub(super) fn allocate_id(&self, state: &State) -> String {
        loop {
            let id = format!("job_{}", self.next_id.fetch_add(1, Ordering::Relaxed) + 1);
            if !state.jobs.contains_key(&id) {
                return id;
            }
        }
    }

    pub(super) async fn notify_for(&self, lane: &str) -> Option<Arc<Notify>> {
        self.state
            .lock()
            .await
            .lanes
            .get(lane)
            .map(|lane| lane.notify.clone())
    }

    /// Inserts a job onto the conveyor belt and returns `(job, start_dispatcher, needs_timer)`.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn insert_job(
        self: &Arc<Self>,
        state: &mut State,
        lane: &str,
        new: NewJob,
        coalesce: Option<super::coalesce::CoalesceKey>,
        parent_job_id: Option<String>,
        now_ms: i64,
        metadata: Option<serde_json::Value>,
    ) -> Result<(Job, bool, bool), JobError> {
        let deps = deduplicate_deps(&new.depends_on);
        let unresolved_deps = validate_dependencies(state, &deps)?;
        let initial_state = if !unresolved_deps.is_empty() {
            JobState::WaitingDep {
                depends_on: unresolved_deps,
            }
        } else if let Some(spec) = &new.schedule {
            let run_at_ms = cron::initial_due_ms(spec, now_ms)?;
            JobState::Scheduled { run_at_ms }
        } else if new.hold {
            JobState::Held
        } else if new.kind == JobKind::Restart {
            JobState::PendingRestart
        } else if new.kind == JobKind::Prompt {
            JobState::Scheduled { run_at_ms: now_ms }
        } else {
            JobState::Queued
        };

        let id = self.allocate_id(state);
        let sequence = state.sequence;
        state.sequence += 1;
        let cancel = CancellationToken::new();
        self.tokens.insert(&id, cancel.clone());

        let mut start_dispatcher = false;
        let mut needs_timer = false;
        if matches!(initial_state, JobState::Queued) {
            start_dispatcher =
                self.queue_runnable_job(state, id.clone(), lane, new.priority, sequence)?;
        } else if matches!(initial_state, JobState::Scheduled { .. }) {
            needs_timer = true;
        }

        let notify_session_id = new.notify_session_id.or_else(|| new.owner_session.clone());
        let job = Job {
            id: id.clone(),
            kind: new.kind,
            lane: lane.to_owned(),
            command: new.command,
            cwd: new.cwd,
            priority: new.priority,
            owner_session: new.owner_session,
            notify_session_id,
            notify_on_finish: new.notify_on_finish,
            prompt: new.prompt,
            reason: new.reason,
            label: new.label,
            state: initial_state,
            depends_on: deps,
            parent_job_id,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: new.schedule,
            run_count: 0,
            queued_ms: now_ms,
            started_ms: None,
            finished_ms: None,
            output_path: None,
            tree_rev: new.tree_rev,
            subscribers: Vec::new(),
            metadata,
        };
        let (sender, _receiver) = watch::channel(job.clone());
        state.jobs.insert(
            id,
            JobEntry {
                job: job.clone(),
                sender,
                cancel,
                sequence,
                coalesce,
                suppressed_sessions: HashSet::new(),
                schedule_anchor_ms: None,
            },
        );
        if needs_timer {
            self.ensure_timer_started(state);
        }
        Ok((job, start_dispatcher, needs_timer))
    }

    pub(super) async fn launch_or_wake_lane(self: &Arc<Self>, lane: &str, start_dispatcher: bool) {
        if start_dispatcher {
            let fut: crate::service::BoxFuture<'static, ()> =
                Box::pin(Arc::clone(self).dispatch(lane.to_owned()));
            tokio::spawn(fut);
        } else if let Some(notify) = self.notify_for(lane).await {
            notify.notify_one();
        }
    }
}

impl super::JobService {
    /// Queues or schedules a job on the conveyor belt, returning its job id.
    pub async fn enqueue(&self, lane: String, job: NewJob) -> Result<JobId, JobError> {
        self.enqueue_detailed(lane, job).await.map(|res| res.id)
    }

    /// Queues or schedules a job with active-command coalescing details.
    pub async fn enqueue_detailed(
        &self,
        lane: String,
        new: NewJob,
    ) -> Result<EnqueueResult, JobError> {
        self.enqueue_inner(lane, new, None).await
    }

    /// Queues or schedules a job and atomically attaches opaque `metadata`
    /// (persisted with the initial snapshot so a crash before any transition
    /// cannot lose it).
    pub async fn enqueue_with_metadata(
        &self,
        lane: String,
        new: NewJob,
        metadata: serde_json::Value,
    ) -> Result<EnqueueResult, JobError> {
        self.enqueue_inner(lane, new, Some(metadata)).await
    }

    async fn enqueue_inner(
        &self,
        lane: String,
        mut new: NewJob,
        metadata: Option<serde_json::Value>,
    ) -> Result<EnqueueResult, JobError> {
        if lane.trim().is_empty() {
            return Err(JobError::EmptyLane);
        }
        if new.kind == JobKind::Prompt
            && new
                .prompt
                .as_deref()
                .map(str::trim)
                .is_none_or(str::is_empty)
        {
            return Err(JobError::InvalidSchedule(
                "prompt job requires a non-empty prompt".to_owned(),
            ));
        }
        if new.kind == JobKind::Deploy
            || (new.kind == JobKind::Command && crate::budget::is_heavy_lane(&lane))
        {
            self.preflight_budgets(&lane, new.kind).await?;
        }

        let coalesce_eligible = new.kind == JobKind::Command
            && !new.hold
            && new.schedule.is_none()
            && new.depends_on.is_empty();
        let key = if coalesce_eligible {
            coalesce_key(&lane, &new.command, &new.cwd, new.tree_rev.as_deref())
        } else {
            None
        };

        let now = self.inner.clock.now_ms();
        let (job, lane_name, start_dispatcher, needs_timer, coalesced) = {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return Err(JobError::Shutdown);
            }
            if let Some(existing) = coalesced_target(
                &mut state,
                key.as_ref(),
                new.owner_session.as_deref(),
                new.notify_session_id.as_deref(),
            ) {
                (existing, String::new(), false, false, true)
            } else {
                if !coalesce_eligible {
                    new.tree_rev = None;
                }
                let (job, start_dispatcher, needs_timer) = self
                    .inner
                    .insert_job(&mut state, &lane, new, key, None, now, metadata)?;
                (job, lane, start_dispatcher, needs_timer, false)
            }
        };

        self.inner.events.changed(&job);
        if coalesced {
            return Ok(EnqueueResult {
                id: job.id,
                subscribed: true,
            });
        }
        if start_dispatcher {
            tokio::spawn(Arc::clone(&self.inner).dispatch(lane_name));
        } else if let Some(notify) = self.inner.notify_for(&lane_name).await {
            notify.notify_one();
        }
        if needs_timer && matches!(job.state, JobState::Scheduled { run_at_ms } if run_at_ms <= now)
        {
            self.tick_due().await;
        }
        if matches!(job.state, JobState::PendingRestart) {
            self.trigger_pending_restart(&job.id).await?;
        }
        Ok(EnqueueResult {
            id: job.id,
            subscribed: false,
        })
    }

    pub(super) fn push_queued(
        queue: &mut std::collections::BinaryHeap<Queued>,
        priority: i32,
        sequence: u64,
        id: String,
    ) {
        queue.push(Queued {
            priority,
            sequence,
            id,
        });
    }
}

fn deduplicate_deps(deps: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(deps.len());
    for dep in deps {
        let trimmed = dep.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

pub(super) fn validate_dependencies(
    state: &State,
    deps: &[String],
) -> Result<Vec<String>, JobError> {
    let mut unresolved = Vec::new();
    for dep in deps {
        let mut current = dep.clone();
        let mut resolved = false;
        for _ in 0..super::MAX_MERGE_HOPS {
            let Some(entry) = state.jobs.get(&current) else {
                return Err(JobError::UnknownJob(current));
            };
            match &entry.job.state {
                JobState::Merged { target_id } => {
                    current.clone_from(target_id);
                }
                JobState::Succeeded { .. } => {
                    resolved = true;
                    break;
                }
                JobState::Failed { .. } | JobState::Cancelled => {
                    return Err(JobError::InvalidState {
                        id: current,
                        action: "depend on".to_owned(),
                        state: entry.job.state.label().to_owned(),
                    });
                }
                _ => {
                    if !unresolved.contains(&current) {
                        unresolved.push(current.clone());
                    }
                    resolved = true;
                    break;
                }
            }
        }
        if !resolved {
            return Err(JobError::InvalidState {
                id: dep.clone(),
                action: "depend on".to_owned(),
                state: "merged_cycle".to_owned(),
            });
        }
    }
    Ok(unresolved)
}
