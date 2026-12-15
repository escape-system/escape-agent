//! Conveyor supervisor controls: hold, release, merge, split, reorder, and wakeups.

use std::collections::HashSet;

use serde_json::json;

use crate::classifier::classify;
use crate::error::JobError;
use crate::types::{Job, JobKind, JobState, MergeRequest, NewJob, RestartWakeup, SplitRequest};

use super::State;

impl super::JobService {
    /// Pops all pending post-restart wakeups gathered during [`Self::restore`].
    pub async fn take_restart_wakeups(&self) -> Vec<RestartWakeup> {
        let mut state = self.inner.state.lock().await;
        std::mem::take(&mut state.pending_wakeups)
    }

    /// Suppresses automatic finish notifications (used when a caller collected output inline).
    pub async fn suppress_notification(&self, id: &str) {
        let mut state = self.inner.state.lock().await;
        if let Some(entry) = state.jobs.get_mut(id) {
            entry.job.notify_on_finish = false;
            entry.job.subscribers.clear();
            entry.sender.send_replace(entry.job.clone());
        }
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
            ReleaseNext::Prompt(run, due) => self.inner.events.prompt_due(&job, run, due),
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

    /// Merges two or more compatible non-running command jobs into one compound job.
    pub async fn merge_jobs(&self, req: MergeRequest) -> Result<Job, JobError> {
        let source_ids = dedupe_ids(&req.job_ids);
        if source_ids.len() < 2 {
            return Err(JobError::MergeInvalid(
                "at least two distinct job ids are required".to_owned(),
            ));
        }

        let now = self.inner.clock.now_ms();
        let (target_job, updated_sources, start_dispatcher) = {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return Err(JobError::Shutdown);
            }
            let plan = build_merge_plan(&state, &source_ids, &req)?;
            for sid in &source_ids {
                self.inner.tokens.remove(sid);
                if let Some(lane_name) = state.jobs.get(sid).map(|e| e.job.lane.clone())
                    && let Some(lane) = state.lanes.get_mut(&lane_name)
                {
                    lane.queue.retain(|q| q.id != *sid);
                }
            }
            let new = NewJob {
                kind: JobKind::Command,
                command: plan.command,
                cwd: plan.cwd.clone(),
                priority: plan.priority,
                owner_session: plan.owner_session.clone(),
                notify_session_id: plan.notify_session_id,
                notify_on_finish: plan.notify_on_finish,
                prompt: None,
                reason: Some(format!("Merged {} jobs", source_ids.len())),
                label: req.label,
                tree_rev: None,
                depends_on: plan.depends_on,
                hold: req.hold,
                schedule: None,
            };
            let (mut target, start_disp, _) = self
                .inner
                .insert_job(&mut state, &plan.lane, new, None, None, now)?;
            target.merged_from.clone_from(&source_ids);
            target.subscribers = plan.subscribers;
            if let Some(entry) = state.jobs.get_mut(&target.id) {
                entry.job = target.clone();
                entry.sender.send_replace(target.clone());
            }
            let updated = mark_sources_merged(&mut state, &source_ids, &target.id, now);
            (target, updated, start_disp)
        };

        for src in &updated_sources {
            self.inner.events.changed(src);
        }
        self.inner.events.changed(&target_job);
        if !req.hold && matches!(target_job.state, JobState::Queued) {
            self.inner
                .launch_or_wake_lane(&target_job.lane, start_dispatcher)
                .await;
        }
        Ok(target_job)
    }

    /// Splits a queued, held, scheduled, or waiting command job into smaller child jobs.
    pub async fn split_job(&self, req: SplitRequest) -> Result<Vec<Job>, JobError> {
        let commands: Vec<String> = req
            .commands
            .into_iter()
            .map(|c| c.trim().to_owned())
            .filter(|c| !c.is_empty())
            .collect();
        if commands.len() < 2 {
            return Err(JobError::SplitInvalid(
                "at least two non-empty commands are required".to_owned(),
            ));
        }

        let now = self.inner.clock.now_ms();
        let (parent_snap, children, wake_lanes) = {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return Err(JobError::Shutdown);
            }
            let parent = state
                .jobs
                .get(&req.job_id)
                .ok_or_else(|| JobError::UnknownJob(req.job_id.clone()))?
                .job
                .clone();
            validate_split_source(&parent)?;
            self.inner.tokens.remove(&req.job_id);
            if let Some(lane) = state.lanes.get_mut(&parent.lane) {
                lane.queue.retain(|q| q.id != req.job_id);
            }

            let mut children = Vec::with_capacity(commands.len());
            let mut wake_lanes: Vec<(String, bool)> = Vec::new();
            let mut prev_id: Option<String> = None;
            let was_held = matches!(parent.state, JobState::Held);

            for cmd in commands {
                let resolved_lane =
                    classify(&cmd, &parent.cwd).map_or_else(|| parent.lane.clone(), |r| r.lane);
                let deps = if req.sequential {
                    match &prev_id {
                        Some(prev) => vec![prev.clone()],
                        None => parent.depends_on.clone(),
                    }
                } else {
                    parent.depends_on.clone()
                };
                let new = NewJob {
                    kind: JobKind::Command,
                    command: cmd,
                    cwd: parent.cwd.clone(),
                    priority: req.priority.unwrap_or(parent.priority),
                    owner_session: parent.owner_session.clone(),
                    notify_session_id: parent.notify_session_id.clone(),
                    notify_on_finish: parent.notify_on_finish,
                    prompt: None,
                    reason: req.reason.clone(),
                    label: parent.label.clone(),
                    tree_rev: None,
                    depends_on: deps,
                    hold: was_held,
                    schedule: parent.schedule.clone().filter(|_| prev_id.is_none()),
                };
                let (child, start_disp, _) = self.inner.insert_job(
                    &mut state,
                    &resolved_lane,
                    new,
                    None,
                    Some(parent.id.clone()),
                    now,
                )?;
                prev_id = Some(child.id.clone());
                if matches!(child.state, JobState::Queued) {
                    wake_lanes.push((child.lane.clone(), start_disp));
                }
                children.push(child);
            }

            let child_ids: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
            let p_entry = state.jobs.get_mut(&parent.id).expect("parent exists");
            p_entry.job.state = JobState::Cancelled;
            p_entry.job.notify_on_finish = false;
            p_entry.job.finished_ms = Some(now);
            p_entry.job.reason = req
                .reason
                .or_else(|| Some(format!("Split into {} child jobs", child_ids.len())));
            p_entry.job.metadata = Some(json!({ "splitInto": child_ids }));
            let p_snap = p_entry.job.clone();
            p_entry.sender.send_replace(p_snap.clone());
            (p_snap, children, wake_lanes)
        };

        self.inner.events.changed(&parent_snap);
        for child in &children {
            self.inner.events.changed(child);
        }
        for (lane, start_disp) in wake_lanes {
            self.inner.launch_or_wake_lane(&lane, start_disp).await;
        }
        Ok(children)
    }
}

struct MergePlan {
    lane: String,
    cwd: std::path::PathBuf,
    command: String,
    priority: i32,
    owner_session: Option<String>,
    notify_session_id: Option<String>,
    notify_on_finish: bool,
    depends_on: Vec<String>,
    subscribers: Vec<String>,
}

fn dedupe_ids(ids: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::with_capacity(ids.len());
    for id in ids {
        let trimmed = id.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_owned()) {
            out.push(trimmed.to_owned());
        }
    }
    out
}

fn build_merge_plan(
    state: &State,
    source_ids: &[String],
    req: &MergeRequest,
) -> Result<MergePlan, JobError> {
    let source_set: HashSet<&str> = source_ids.iter().map(String::as_str).collect();
    let mut sources = Vec::with_capacity(source_ids.len());
    for id in source_ids {
        let job = &state
            .jobs
            .get(id)
            .ok_or_else(|| JobError::UnknownJob(id.clone()))?
            .job;
        if job.kind != JobKind::Command {
            return Err(JobError::MergeInvalid(format!(
                "job `{id}` is not a command job"
            )));
        }
        if !matches!(
            job.state,
            JobState::Queued
                | JobState::Held
                | JobState::Scheduled { .. }
                | JobState::WaitingDep { .. }
        ) {
            return Err(JobError::MergeInvalid(format!(
                "job `{id}` in state `{}` cannot be merged",
                job.state.label()
            )));
        }
        sources.push(job);
    }

    let first = sources[0];
    let explicit_cmd = req
        .command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty());
    if explicit_cmd.is_none()
        && sources
            .iter()
            .any(|j| j.lane != first.lane || j.cwd != first.cwd)
    {
        return Err(JobError::MergeInvalid(
            "jobs on different lanes or cwds require an explicit merged `command`".to_owned(),
        ));
    }

    let command = if let Some(cmd) = explicit_cmd {
        cmd.to_owned()
    } else {
        let sep = req.separator.as_deref().unwrap_or(" && ");
        sources
            .iter()
            .map(|j| j.command.as_str())
            .collect::<Vec<_>>()
            .join(sep)
    };
    let mut subscribers = Vec::new();
    for j in &sources {
        for sid in j
            .subscribers
            .iter()
            .chain(j.notify_session_id.iter())
            .chain(j.owner_session.iter())
        {
            if !subscribers.contains(sid) {
                subscribers.push(sid.clone());
            }
        }
    }
    let mut depends_on = Vec::new();
    for j in &sources {
        for dep in &j.depends_on {
            if !source_set.contains(dep.as_str()) && !depends_on.contains(dep) {
                depends_on.push(dep.clone());
            }
        }
    }

    Ok(MergePlan {
        lane: first.lane.clone(),
        cwd: first.cwd.clone(),
        command,
        priority: req
            .priority
            .unwrap_or_else(|| sources.iter().map(|j| j.priority).max().unwrap_or(0)),
        owner_session: first
            .owner_session
            .clone()
            .or_else(|| req.owner_session.clone()),
        notify_session_id: first
            .notify_session_id
            .clone()
            .or_else(|| subscribers.first().cloned()),
        notify_on_finish: sources.iter().any(|j| j.notify_on_finish),
        depends_on,
        subscribers,
    })
}

fn mark_sources_merged(
    state: &mut State,
    source_ids: &[String],
    target_id: &str,
    now: i64,
) -> Vec<Job> {
    let mut out = Vec::with_capacity(source_ids.len());
    for id in source_ids {
        if let Some(entry) = state.jobs.get_mut(id) {
            entry.job.state = JobState::Merged {
                target_id: target_id.to_owned(),
            };
            entry.job.merged_into = Some(target_id.to_owned());
            entry.job.notify_on_finish = false;
            entry.job.finished_ms = Some(now);
            let snap = entry.job.clone();
            entry.sender.send_replace(snap.clone());
            out.push(snap);
        }
    }
    out
}

fn validate_split_source(parent: &Job) -> Result<(), JobError> {
    if parent.kind != JobKind::Command {
        return Err(JobError::SplitInvalid(format!(
            "job `{}` is not a command job",
            parent.id
        )));
    }
    if !matches!(
        parent.state,
        JobState::Queued
            | JobState::Held
            | JobState::Scheduled { .. }
            | JobState::WaitingDep { .. }
    ) {
        return Err(JobError::SplitInvalid(format!(
            "job `{}` in state `{}` cannot be split",
            parent.id,
            parent.state.label()
        )));
    }
    Ok(())
}
