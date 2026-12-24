//! Conveyor lane dispatcher, terminal handler, and dependency resolution.

use std::panic::AssertUnwindSafe;
use std::sync::Arc;

use futures_util::FutureExt;

use crate::types::{Job, JobKind, JobState, RunnerResult};

impl super::Inner {
    /// Starts dispatchers for every lane that has queued work after boot restore.
    pub(super) async fn resume_dispatchers(self: &Arc<Self>) {
        let lanes: Vec<String> = {
            let mut state = self.state.lock().await;
            let names: Vec<String> = state
                .lanes
                .iter()
                .filter(|(_, lane)| {
                    !lane.dispatcher_started && (!lane.queue.is_empty() || lane.active > 0)
                })
                .map(|(name, _)| name.clone())
                .collect();
            for name in &names {
                if let Some(lane) = state.lanes.get_mut(name) {
                    lane.dispatcher_started = true;
                }
            }
            names
        };
        for lane in lanes {
            tokio::spawn(Arc::clone(self).dispatch(lane));
        }
    }

    pub(super) fn dispatch(
        self: Arc<Self>,
        lane_name: String,
    ) -> crate::service::BoxFuture<'static, ()> {
        Box::pin(async move {
            loop {
                let (next_job, notify) = {
                    let mut state = self.state.lock().await;
                    if state.shutdown {
                        return;
                    }
                    let state = &mut *state;
                    let Some(lane) = state.lanes.get_mut(&lane_name) else {
                        return;
                    };
                    if lane.active >= lane.limit {
                        (None, lane.notify.clone())
                    } else {
                        let mut popped = None;
                        while let Some(queued) = lane.queue.pop() {
                            let Some(entry) = state.jobs.get_mut(&queued.id) else {
                                continue;
                            };
                            if !matches!(entry.job.state, JobState::Queued) {
                                continue;
                            }
                            let now = self.clock.now_ms();
                            entry.job.state = JobState::Running;
                            entry.job.started_ms = Some(now);
                            let snap = entry.job.clone();
                            let cancel = entry.cancel.clone();
                            entry.sender.send_replace(snap.clone());
                            lane.active += 1;
                            popped = Some((snap, cancel));
                            break;
                        }
                        (popped, lane.notify.clone())
                    }
                };
                let Some((job, cancel)) = next_job else {
                    notify.notified().await;
                    continue;
                };
                self.events.changed(&job);
                let runner = self.runner.clone();
                let deploy_runner = self.deploy_runner();
                let job_for_run = Arc::new(job);
                let job_id = job_for_run.id.clone();
                let finish_lane = lane_name.clone();
                let this = self.clone();
                tokio::spawn(async move {
                    let this = this;
                    let run = async {
                        match job_for_run.kind {
                            JobKind::Deploy => match deploy_runner {
                                Some(deploy) => deploy.run_cancellable(&job_for_run, cancel).await,
                                None => RunnerResult::failure(
                                    -1,
                                    format!(
                                        "deploy runner is not configured for job `{}`",
                                        job_for_run.id
                                    ),
                                ),
                            },
                            _ => runner.run(&job_for_run).await,
                        }
                    };
                    let result = AssertUnwindSafe(run)
                        .catch_unwind()
                        .await
                        .unwrap_or_else(|_| RunnerResult::failure(-1, "job runner panicked"));
                    this.finish(&finish_lane, &job_id, result).await;
                });
            }
        })
    }

    pub(super) async fn finish(self: &Arc<Self>, lane_name: &str, id: &str, result: RunnerResult) {
        self.tokens.remove(id);
        let RunnerResult {
            exit,
            message,
            output_path,
        } = result;
        let changed = {
            let mut state = self.state.lock().await;
            if let Some(lane) = state.lanes.get_mut(lane_name) {
                lane.active = lane.active.saturating_sub(1);
                lane.notify.notify_one();
            }
            let now = self.clock.now_ms();
            let Some(entry) = state.jobs.get_mut(id) else {
                return;
            };
            if !matches!(entry.job.state, JobState::Running) {
                return;
            }
            entry.job.state = if exit == 0 {
                JobState::Succeeded { exit: 0 }
            } else {
                JobState::Failed {
                    exit,
                    message: message
                        .unwrap_or_else(|| format!("command exited with status {exit}")),
                }
            };
            entry.job.output_path = output_path;
            entry.job.finished_ms = Some(now);
            let snap = entry.job.clone();
            entry.sender.send_replace(snap.clone());
            snap
        };
        if changed.kind == JobKind::Deploy {
            let _ = self.events.persist_sync(&changed).await;
        }
        self.events.changed(&changed);
        {
            let mut state = self.state.lock().await;
            super::jobs::prune_terminal_excess_except(
                &mut state,
                super::jobs::IN_MEMORY_TERMINAL_CAP,
                Some(id),
            );
        }
        self.resolve_dependents(id, exit == 0).await;
    }

    /// Unlocks or fails downstream jobs waiting on `completed_id`.
    pub(super) async fn resolve_dependents(self: &Arc<Self>, completed_id: &str, succeeded: bool) {
        let now = self.clock.now_ms();
        let mut effects = DepEffects::default();
        {
            let mut state = self.state.lock().await;
            let waiting_ids: Vec<String> = state
                .jobs
                .iter()
                .filter_map(|(id, e)| match &e.job.state {
                    JobState::WaitingDep { depends_on }
                        if depends_on.iter().any(|d| d == completed_id) =>
                    {
                        Some(id.clone())
                    }
                    _ => None,
                })
                .collect();

            for wid in waiting_ids {
                self.step_dependent(&mut state, &wid, completed_id, succeeded, now, &mut effects);
            }
        }
        effects.flush(self).await;
    }

    fn step_dependent(
        self: &Arc<Self>,
        state: &mut super::State,
        wid: &str,
        completed_id: &str,
        succeeded: bool,
        now: i64,
        effects: &mut DepEffects,
    ) {
        if !succeeded {
            if let Some(entry) = state.jobs.get_mut(wid) {
                entry.job.state = JobState::Failed {
                    exit: -1,
                    message: format!("dependency `{completed_id}` failed or cancelled"),
                };
                entry.job.finished_ms = Some(now);
                self.tokens.remove(wid);
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                effects.failed_ids.push(wid.to_owned());
                effects.changed.push(snap);
            }
            return;
        }
        let remaining: Vec<String> = match state.jobs.get(wid) {
            Some(entry) => match &entry.job.state {
                JobState::WaitingDep { depends_on } => depends_on
                    .iter()
                    .filter(|d| *d != completed_id)
                    .cloned()
                    .collect(),
                _ => return,
            },
            None => return,
        };
        if !remaining.is_empty() {
            if let Some(entry) = state.jobs.get_mut(wid) {
                entry.job.state = JobState::WaitingDep {
                    depends_on: remaining,
                };
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                effects.changed.push(snap);
            }
            return;
        }
        let (kind, lane, priority, seq, schedule) = {
            let e = state.jobs.get(wid).expect("checked");
            (
                e.job.kind,
                e.job.lane.clone(),
                e.job.priority,
                e.sequence,
                e.job.schedule.clone(),
            )
        };
        if let Some(spec) = schedule {
            self.promote_scheduled_dependent(state, wid, &spec, now, effects);
            return;
        }
        match kind {
            JobKind::Command | JobKind::Deploy => {
                self.promote_ready_command(state, wid, lane, priority, seq, now, effects);
            }
            JobKind::Prompt => {
                let entry = state.jobs.get_mut(wid).expect("checked");
                entry.job.run_count += 1;
                entry.job.state = JobState::Succeeded { exit: 0 };
                entry.job.finished_ms = Some(now);
                let run = entry.job.run_count;
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                effects.changed.push(snap.clone());
                effects.prompt_fires.push((snap, run));
            }
            JobKind::Restart => {
                let entry = state.jobs.get_mut(wid).expect("checked");
                entry.job.state = JobState::PendingRestart;
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                effects.changed.push(snap);
                effects.restart_ids.push(wid.to_owned());
            }
        }
    }

    fn promote_scheduled_dependent(
        self: &Arc<Self>,
        state: &mut super::State,
        wid: &str,
        spec: &crate::types::JobScheduleSpec,
        now: i64,
        effects: &mut DepEffects,
    ) {
        match crate::cron::initial_due_ms(spec, now) {
            Ok(due) => {
                if let Some(entry) = state.jobs.get_mut(wid) {
                    entry.job.state = JobState::Scheduled { run_at_ms: due };
                    let snap = entry.job.clone();
                    entry.sender.send_replace(snap.clone());
                    effects.changed.push(snap);
                    self.ensure_timer_started(state);
                }
            }
            Err(err) => {
                if let Some(entry) = state.jobs.get_mut(wid) {
                    entry.job.state = JobState::Failed {
                        exit: -1,
                        message: format!("invalid schedule after dependency resolved: {err}"),
                    };
                    entry.job.finished_ms = Some(now);
                    self.tokens.remove(wid);
                    let snap = entry.job.clone();
                    entry.sender.send_replace(snap.clone());
                    effects.failed_ids.push(wid.to_owned());
                    effects.changed.push(snap);
                }
            }
        }
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "Internal dependent promotion helper."
    )]
    fn promote_ready_command(
        self: &Arc<Self>,
        state: &mut super::State,
        wid: &str,
        lane: String,
        priority: i32,
        seq: u64,
        now: i64,
        effects: &mut DepEffects,
    ) {
        let next_state = if let Ok(start) =
            self.queue_runnable_job(state, wid.to_owned(), &lane, priority, seq)
        {
            effects.wake_lanes.push((lane, start));
            JobState::Queued
        } else {
            // Queue temporarily full: schedule a 1s retry instead of stranding in WaitingDep.
            self.ensure_timer_started(state);
            JobState::Scheduled {
                run_at_ms: now.saturating_add(1_000),
            }
        };
        let entry = state.jobs.get_mut(wid).expect("checked");
        entry.job.state = next_state;
        let snap = entry.job.clone();
        entry.sender.send_replace(snap.clone());
        effects.changed.push(snap);
    }
}

#[derive(Default)]
struct DepEffects {
    changed: Vec<Job>,
    failed_ids: Vec<String>,
    wake_lanes: Vec<(String, bool)>,
    prompt_fires: Vec<(Job, u32)>,
    restart_ids: Vec<String>,
}

impl DepEffects {
    async fn flush(self, inner: &Arc<super::Inner>) {
        for snap in self.changed {
            inner.events.changed(&snap);
        }
        for (job, run) in self.prompt_fires {
            super::emit_prompt_due(&inner.events, &job, run, inner.clock.now_ms()).await;
        }
        for (lane, start) in self.wake_lanes {
            inner.launch_or_wake_lane(&lane, start).await;
        }
        for rid in self.restart_ids {
            let _ = super::JobService::from_inner(inner)
                .trigger_pending_restart(&rid)
                .await;
        }
        for fid in self.failed_ids {
            Box::pin(inner.resolve_dependents(&fid, false)).await;
        }
    }
}
