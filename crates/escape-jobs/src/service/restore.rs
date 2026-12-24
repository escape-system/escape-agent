//! Boot restore of persisted jobs, restarts, timers, and dependencies.

use std::collections::{HashMap, HashSet};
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

fn collect_active_dep_targets(records: &[JobRecord]) -> HashSet<String> {
    let by_id: HashMap<&str, &JobRecord> = records.iter().map(|r| (r.id.as_str(), r)).collect();
    let mut targets = HashSet::new();
    for record in records {
        let deps: &[String] = match &record.state {
            JobState::WaitingDep { depends_on } => depends_on,
            JobState::Held => &record.depends_on,
            _ => continue,
        };
        for dep in deps {
            let mut cur = dep.as_str();
            for _ in 0..super::MAX_MERGE_HOPS {
                if !targets.insert(cur.to_owned()) {
                    break;
                }
                match by_id.get(cur).map(|r| &r.state) {
                    Some(JobState::Merged { target_id }) => cur = target_id.as_str(),
                    _ => break,
                }
            }
        }
    }
    targets
}

fn resolve_dep_chain(state: &super::State, dep: &str) -> Option<String> {
    let mut current = dep.to_owned();
    for _ in 0..super::MAX_MERGE_HOPS {
        match state.jobs.get(&current).map(|e| &e.job.state) {
            Some(JobState::Merged { target_id }) if state.jobs.contains_key(target_id) => {
                current.clone_from(target_id);
            }
            _ => return Some(current),
        }
    }
    None
}

fn record_settled(
    settled: &mut Vec<(String, bool)>,
    seen: &mut HashSet<String>,
    id: &str,
    ok: bool,
) {
    if seen.insert(id.to_owned()) {
        settled.push((id.to_owned(), ok));
    }
}

fn rewrite_waiting_deps_and_collect_settled(
    state: &mut super::State,
    tokens: &super::CancellationTokens,
    now: i64,
    restored: &mut Vec<Job>,
    settled: &mut Vec<(String, bool)>,
    seen_settled: &mut HashSet<String>,
) {
    let waiting_ids: Vec<String> = state
        .jobs
        .iter()
        .filter_map(|(id, entry)| match &entry.job.state {
            JobState::WaitingDep { .. } => Some(id.clone()),
            _ => None,
        })
        .collect();
    for wid in waiting_ids {
        let deps = match state.jobs.get(&wid).map(|e| &e.job.state) {
            Some(JobState::WaitingDep { depends_on }) => depends_on.clone(),
            _ => continue,
        };
        let mut resolved_deps = Vec::with_capacity(deps.len());
        let mut rewritten = false;
        let mut cycle_error = false;
        for dep in &deps {
            if let Some(target) = resolve_dep_chain(state, dep) {
                if target != *dep {
                    rewritten = true;
                }
                if !resolved_deps.contains(&target) {
                    resolved_deps.push(target);
                }
            } else {
                cycle_error = true;
                break;
            }
        }
        if cycle_error {
            if let Some(entry) = state.jobs.get_mut(&wid) {
                entry.job.state = JobState::Failed {
                    exit: -1,
                    message: "dependency merge cycle detected during restore".to_owned(),
                };
                entry.job.finished_ms = Some(now);
                tokens.remove(&wid);
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                restored.push(snap);
                record_settled(settled, seen_settled, &wid, false);
            }
            continue;
        }
        if rewritten && let Some(entry) = state.jobs.get_mut(&wid) {
            entry.job.state = JobState::WaitingDep {
                depends_on: resolved_deps.clone(),
            };
            entry.job.depends_on.clone_from(&resolved_deps);
            let snap = entry.job.clone();
            entry.sender.send_replace(snap.clone());
            restored.push(snap);
        }
        for dep in resolved_deps {
            match state.jobs.get(&dep).map(|e| &e.job.state) {
                Some(JobState::Succeeded { .. }) => {
                    record_settled(settled, seen_settled, &dep, true);
                }
                Some(JobState::Failed { .. } | JobState::Cancelled) => {
                    record_settled(settled, seen_settled, &dep, false);
                }
                _ => {}
            }
        }
    }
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
        let mut seen_settled: HashSet<String> = HashSet::new();
        let active_dep_targets = collect_active_dep_targets(&records);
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
                    record_settled(&mut settled_for_deps, &mut seen_settled, &id, true);
                } else if matches!(job.state, JobState::Failed { .. } | JobState::Cancelled)
                    && (publish || active_dep_targets.contains(&id))
                {
                    record_settled(&mut settled_for_deps, &mut seen_settled, &id, false);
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
                        suppressed_sessions: HashSet::new(),
                        schedule_anchor_ms: None,
                    },
                );
            }
            rewrite_waiting_deps_and_collect_settled(
                &mut state,
                &self.inner.tokens,
                now,
                &mut restored,
                &mut settled_for_deps,
                &mut seen_settled,
            );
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
