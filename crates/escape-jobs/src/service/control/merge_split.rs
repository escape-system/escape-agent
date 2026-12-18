//! Merge and split conveyor controls.

use std::collections::HashSet;

use serde_json::json;

use crate::classifier::classify;
use crate::error::JobError;
use crate::types::{Job, JobKind, JobState, MergeRequest, NewJob, SplitRequest};

use super::super::State;

impl super::super::JobService {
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
                .insert_job(&mut state, &plan.lane, new, None, None, now, None)?;
            target.merged_from.clone_from(&source_ids);
            target.subscribers = plan.subscribers;
            if let Some(entry) = state.jobs.get_mut(&target.id) {
                entry.job = target.clone();
                entry.sender.send_replace(target.clone());
            }
            let mut updated = mark_sources_merged(&mut state, &source_ids, &target.id, now);
            updated.extend(retarget_waiting_dependents(
                &mut state,
                &source_ids,
                std::slice::from_ref(&target.id),
            ));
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
        let (parent_snap, children, wake_lanes, retargeted) = {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return Err(JobError::Shutdown);
            }
            let (parent, parent_seq, parent_token) = {
                let entry = state
                    .jobs
                    .get(&req.job_id)
                    .ok_or_else(|| JobError::UnknownJob(req.job_id.clone()))?;
                (entry.job.clone(), entry.sequence, entry.cancel.clone())
            };
            validate_split_source(&parent)?;
            self.inner.tokens.remove(&req.job_id);
            let removed_from_lane = state.lanes.get_mut(&parent.lane).is_some_and(|lane| {
                let before = lane.queue.len();
                lane.queue.retain(|q| q.id != req.job_id);
                lane.queue.len() < before
            });

            let mut children: Vec<Job> = Vec::with_capacity(commands.len());
            let mut wake_lanes: Vec<(String, bool)> = Vec::new();
            let mut prev_id: Option<String> = None;

            for cmd in commands {
                let resolved_lane =
                    classify(&cmd, &parent.cwd).map_or_else(|| parent.lane.clone(), |r| r.lane);
                let new = build_split_new_job(
                    &parent,
                    cmd,
                    req.priority,
                    req.reason.as_ref(),
                    req.sequential,
                    prev_id.as_deref(),
                );
                let (child, start_disp, _) = self
                    .inner
                    .insert_job(
                        &mut state,
                        &resolved_lane,
                        new,
                        None,
                        Some(parent.id.clone()),
                        now,
                        None,
                    )
                    .inspect_err(|_| {
                        rollback_split(
                            &self.inner,
                            &mut state,
                            &children,
                            &parent,
                            parent_seq,
                            &parent_token,
                            removed_from_lane,
                        );
                    })?;
                prev_id = Some(child.id.clone());
                if matches!(child.state, JobState::Queued) {
                    wake_lanes.push((child.lane.clone(), start_disp));
                }
                children.push(child);
            }

            let child_ids: Vec<String> = children.iter().map(|c| c.id.clone()).collect();
            let (p_snap, retargeted) =
                finalize_split_parent(&mut state, &parent.id, &child_ids, req.reason, now);
            (p_snap, children, wake_lanes, retargeted)
        };

        self.inner.events.changed(&parent_snap);
        for child in &children {
            self.inner.events.changed(child);
        }
        for dep in &retargeted {
            self.inner.events.changed(dep);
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

fn build_split_new_job(
    parent: &Job,
    cmd: String,
    priority: Option<i32>,
    reason: Option<&String>,
    sequential: bool,
    prev_id: Option<&str>,
) -> NewJob {
    let depends_on = if sequential {
        match prev_id {
            Some(prev) => vec![prev.to_owned()],
            None => parent.depends_on.clone(),
        }
    } else {
        parent.depends_on.clone()
    };
    NewJob {
        kind: JobKind::Command,
        command: cmd,
        cwd: parent.cwd.clone(),
        priority: priority.unwrap_or(parent.priority),
        owner_session: parent.owner_session.clone(),
        notify_session_id: parent.notify_session_id.clone(),
        notify_on_finish: parent.notify_on_finish,
        prompt: None,
        reason: reason.cloned(),
        label: parent.label.clone(),
        tree_rev: None,
        depends_on,
        hold: matches!(parent.state, JobState::Held),
        schedule: parent.schedule.clone().filter(|_| prev_id.is_none()),
    }
}

fn rollback_split(
    inner: &super::super::Inner,
    state: &mut State,
    children: &[Job],
    parent: &Job,
    parent_seq: u64,
    parent_token: &tokio_util::sync::CancellationToken,
    removed_from_lane: bool,
) {
    for rolled in children {
        state.jobs.remove(&rolled.id);
        inner.tokens.remove(&rolled.id);
        if let Some(lane_state) = state.lanes.get_mut(&rolled.lane) {
            lane_state.queue.retain(|q| q.id != rolled.id);
        }
    }
    inner.tokens.insert(&parent.id, parent_token.clone());
    if removed_from_lane && let Some(lane) = state.lanes.get_mut(&parent.lane) {
        super::super::JobService::push_queued(
            &mut lane.queue,
            parent.priority,
            parent_seq,
            parent.id.clone(),
        );
    }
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
    if merge_creates_cycle(state, &source_set, &depends_on) {
        return Err(JobError::MergeInvalid(
            "merging these jobs would create a dependency cycle".to_owned(),
        ));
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

fn finalize_split_parent(
    state: &mut State,
    parent_id: &str,
    child_ids: &[String],
    reason: Option<String>,
    now: i64,
) -> (Job, Vec<Job>) {
    let p_entry = state.jobs.get_mut(parent_id).expect("parent exists");
    p_entry.job.state = JobState::Cancelled;
    p_entry.job.notify_on_finish = false;
    p_entry.job.finished_ms = Some(now);
    p_entry.job.reason =
        reason.or_else(|| Some(format!("Split into {} child jobs", child_ids.len())));
    p_entry.job.metadata = Some(json!({ "splitInto": child_ids }));
    let p_snap = p_entry.job.clone();
    p_entry.sender.send_replace(p_snap.clone());
    let retargeted = retarget_waiting_dependents(
        state,
        std::slice::from_ref(&parent_id.to_owned()),
        child_ids,
    );
    (p_snap, retargeted)
}

fn merge_creates_cycle(state: &State, source_set: &HashSet<&str>, initial_deps: &[String]) -> bool {
    let mut visited = HashSet::new();
    let mut stack: Vec<&str> = initial_deps.iter().map(String::as_str).collect();
    while let Some(id) = stack.pop() {
        if source_set.contains(id) {
            return true;
        }
        if !visited.insert(id) {
            continue;
        }
        if let Some(entry) = state.jobs.get(id) {
            for dep in &entry.job.depends_on {
                stack.push(dep.as_str());
            }
            if let JobState::WaitingDep { depends_on } = &entry.job.state {
                for dep in depends_on {
                    stack.push(dep.as_str());
                }
            }
        }
    }
    false
}

fn retarget_waiting_dependents(
    state: &mut State,
    old_ids: &[String],
    replacements: &[String],
) -> Vec<Job> {
    let mut updated = Vec::new();
    for entry in state.jobs.values_mut() {
        let state_has_dep = matches!(
            &entry.job.state,
            JobState::WaitingDep { depends_on }
                if depends_on.iter().any(|d| old_ids.contains(d))
        );
        let list_has_dep = matches!(
            entry.job.state,
            JobState::WaitingDep { .. } | JobState::Held
        ) && entry.job.depends_on.iter().any(|d| old_ids.contains(d));
        if !(state_has_dep || list_has_dep) || replacements.iter().any(|rep| rep == &entry.job.id) {
            continue;
        }
        if let JobState::WaitingDep { depends_on } = &mut entry.job.state {
            *depends_on = replace_dep_ids(depends_on, old_ids, replacements);
        }
        entry.job.depends_on = replace_dep_ids(&entry.job.depends_on, old_ids, replacements);
        let snap = entry.job.clone();
        entry.sender.send_replace(snap.clone());
        updated.push(snap);
    }
    updated
}

fn replace_dep_ids(list: &[String], old_ids: &[String], replacements: &[String]) -> Vec<String> {
    let mut out = Vec::new();
    for id in list {
        if old_ids.iter().any(|old| old == id) {
            out.extend(replacements.iter().cloned());
        } else {
            out.push(id.clone());
        }
    }
    dedupe_ids(&out)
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
