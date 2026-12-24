//! Conveyor status queries, filtering, subscriber detach, and waits.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use crate::error::JobError;
use crate::types::{Job, JobKind, JobState, LaneStatus};

use super::{lane_status_snapshot, timeout_error};

/// Maximum terminal job entries retained in memory between cleanups.
pub(super) const IN_MEMORY_TERMINAL_CAP: usize = 200;

fn active_dep_targets(state: &super::State) -> HashSet<String> {
    let mut deps = HashSet::new();
    for entry in state.jobs.values() {
        let list: &[String] = match &entry.job.state {
            JobState::WaitingDep { depends_on } => depends_on,
            JobState::Held => &entry.job.depends_on,
            _ => continue,
        };
        for dep in list {
            let mut cur = dep.as_str();
            for _ in 0..super::MAX_MERGE_HOPS {
                if !deps.insert(cur.to_owned()) {
                    break;
                }
                match state.jobs.get(cur).map(|e| &e.job.state) {
                    Some(JobState::Merged { target_id }) => cur = target_id.as_str(),
                    _ => break,
                }
            }
        }
    }
    deps
}

pub(super) fn prune_terminal_excess(state: &mut super::State, max_keep: usize) {
    prune_terminal_excess_except(state, max_keep, None);
}

pub(super) fn prune_terminal_excess_except(
    state: &mut super::State,
    max_keep: usize,
    exclude: Option<&str>,
) {
    let protected = active_dep_targets(state);
    let mut removable: Vec<(String, i64, u64)> = state
        .jobs
        .iter()
        .filter_map(|(id, entry)| {
            if entry.job.state.is_terminal()
                && !protected.contains(id)
                && exclude.is_none_or(|ex| id != ex)
            {
                Some((
                    id.clone(),
                    entry.job.finished_ms.unwrap_or(entry.job.queued_ms),
                    entry.sequence,
                ))
            } else {
                None
            }
        })
        .collect();
    if removable.len() <= max_keep {
        return;
    }
    // Evict oldest finished entries first while preserving the newest `max_keep`.
    removable.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| b.2.cmp(&a.2)));
    for (id, _, _) in removable.into_iter().skip(max_keep) {
        state.jobs.remove(&id);
    }
}

fn sort_jobs(
    mut active: Vec<(u64, Job)>,
    mut terminal: Vec<(u64, Job)>,
    include_terminal: bool,
    terminal_cap: Option<usize>,
) -> Vec<Job> {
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
        if let Some(cap) = terminal_cap {
            terminal.truncate(cap);
        }
        out.extend(terminal.into_iter().map(|(_, job)| job));
    }
    out
}

impl super::JobService {
    /// Returns per-lane concurrency and depth snapshot.
    pub async fn status(&self, lane: Option<&str>) -> Vec<LaneStatus> {
        let state = self.inner.state.lock().await;
        lane_status_snapshot(|name| self.effective_concurrency(name), &state, lane)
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
        sort_jobs(active, terminal, include_terminal, Some(TERMINAL_CAP))
    }

    /// Lists jobs owned by, notifying, or subscribed to by any session in
    /// `session_ids`, without truncating matches behind unrelated global
    /// terminal jobs.
    pub async fn jobs_for_sessions(
        &self,
        session_ids: &[String],
        include_terminal: bool,
    ) -> Vec<Job> {
        if session_ids.is_empty() {
            return Vec::new();
        }
        let wanted: HashSet<&str> = session_ids.iter().map(String::as_str).collect();
        let state = self.inner.state.lock().await;
        let mut active = Vec::new();
        let mut terminal = Vec::new();
        for entry in state.jobs.values() {
            let job = &entry.job;
            let matches_session = job
                .owner_session
                .as_deref()
                .is_some_and(|sid| wanted.contains(sid))
                || job
                    .notify_session_id
                    .as_deref()
                    .is_some_and(|sid| wanted.contains(sid))
                || job
                    .subscribers
                    .iter()
                    .any(|sid| wanted.contains(sid.as_str()));
            if !matches_session {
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
        sort_jobs(active, terminal, include_terminal, None)
    }

    /// Returns the number of terminal jobs currently held in memory (optionally filtered by lane).
    pub async fn terminal_count(&self, lane: Option<&str>) -> usize {
        let state = self.inner.state.lock().await;
        state
            .jobs
            .values()
            .filter(|entry| {
                entry.job.state.is_terminal() && lane.is_none_or(|target| entry.job.lane == target)
            })
            .count()
    }

    /// Removes terminal jobs from memory (except targets still awaited by a `WaitingDep` job).
    pub async fn clear_terminal(&self, lane: Option<&str>) -> usize {
        let mut state = self.inner.state.lock().await;
        let protected = active_dep_targets(&state);
        let ids: Vec<String> = state
            .jobs
            .iter()
            .filter_map(|(id, entry)| {
                if entry.job.state.is_terminal()
                    && lane.is_none_or(|target| entry.job.lane == target)
                    && !protected.contains(id)
                {
                    Some(id.clone())
                } else {
                    None
                }
            })
            .collect();
        let count = ids.len();
        for id in ids {
            state.jobs.remove(&id);
        }
        count
    }

    /// Drops one session's interest in a coalesced command job (chasing merges).
    pub async fn unsubscribe(&self, id: &str, session: &str) -> Result<bool, JobError> {
        enum UnsubOutcome {
            Terminal,
            Updated(Job),
            Cancelled(Job, tokio_util::sync::CancellationToken),
        }
        let outcome = {
            let mut state = self.inner.state.lock().await;
            let mut target = id.to_owned();
            let mut hops = 0usize;
            while let Some(entry) = state.jobs.get(&target) {
                if let JobState::Merged { target_id } = &entry.job.state {
                    if hops >= super::MAX_MERGE_HOPS {
                        return Err(JobError::UnknownJob(id.to_owned()));
                    }
                    hops += 1;
                    target.clone_from(target_id);
                } else {
                    break;
                }
            }
            let Some(entry) = state.jobs.get_mut(&target) else {
                return Err(JobError::UnknownJob(target));
            };
            if entry.job.state.is_terminal() {
                UnsubOutcome::Terminal
            } else {
                entry.job.subscribers.retain(|known| known != session);
                if entry.job.owner_session.as_deref() == Some(session) {
                    entry.job.owner_session = None;
                }
                if entry.job.notify_session_id.as_deref() == Some(session) {
                    entry.job.notify_session_id = entry
                        .job
                        .owner_session
                        .as_ref()
                        .filter(|sid| !entry.suppressed_sessions.contains(*sid))
                        .cloned()
                        .or_else(|| {
                            entry
                                .job
                                .subscribers
                                .iter()
                                .find(|sid| !entry.suppressed_sessions.contains(*sid))
                                .cloned()
                        });
                }
                if entry.job.owner_session.is_some()
                    || !entry.job.subscribers.is_empty()
                    || entry.job.kind != JobKind::Command
                {
                    let snap = entry.job.clone();
                    entry.sender.send_replace(snap.clone());
                    UnsubOutcome::Updated(snap)
                } else {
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
                    UnsubOutcome::Cancelled(snap, cancel)
                }
            }
        };
        match outcome {
            UnsubOutcome::Terminal => Ok(false),
            UnsubOutcome::Updated(snap) => {
                self.inner.events.updated_silent(&snap);
                Ok(true)
            }
            UnsubOutcome::Cancelled(snap, cancel) => {
                cancel.cancel();
                self.inner.events.changed(&snap);
                Arc::clone(&self.inner)
                    .resolve_dependents(&snap.id, false)
                    .await;
                Ok(false)
            }
        }
    }

    /// Waits for a job to finish; transparently follows `Merged { target_id }`.
    /// Execution timeout starts once the job transitions to `Running` so time
    /// spent queued behind another job in a serialized lane never kills a
    /// freshly started build.
    pub async fn wait(&self, id: &str, timeout: Duration) -> Result<Job, JobError> {
        let mut running_started: Option<tokio::time::Instant> = None;
        let mut target_id = id.to_owned();
        let mut merge_hops = 0usize;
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
                    if merge_hops >= super::MAX_MERGE_HOPS {
                        return Err(JobError::UnknownJob(id.to_owned()));
                    }
                    merge_hops += 1;
                    target_id = merged_to.clone();
                    break;
                }
                if job.state.is_terminal() {
                    return Ok(job);
                }
                if matches!(job.state, JobState::Running) && running_started.is_none() {
                    running_started = Some(tokio::time::Instant::now());
                }
                let wait_future = match running_started {
                    Some(started) => {
                        let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
                            return Err(timeout_error(&target_id, timeout));
                        };
                        if remaining.is_zero() {
                            return Err(timeout_error(&target_id, timeout));
                        }
                        match tokio::time::timeout(remaining, receiver.changed()).await {
                            Ok(res) => res,
                            Err(_) => return Err(timeout_error(&target_id, timeout)),
                        }
                    }
                    None => receiver.changed().await,
                };
                if wait_future.is_err() {
                    return Ok(receiver.borrow().clone());
                }
            }
        }
    }
}
