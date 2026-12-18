//! Event-driven timer scheduler for delayed, interval, and cron conveyor jobs.

use std::sync::Arc;
use std::time::Duration;

use crate::cron;
use crate::types::{Job, JobKind, JobState, NewJob};

struct RepeatCommand {
    lane: String,
    job: NewJob,
    metadata: Option<serde_json::Value>,
    run_at_ms: i64,
    run_count: u32,
}

#[derive(Default)]
struct TickBatch {
    changed_events: Vec<Job>,
    wake_lanes: Vec<(String, bool)>,
    prompt_fires: Vec<(Job, u32, i64)>,
    restart_ids: Vec<String>,
    repeat_commands: Vec<RepeatCommand>,
}

impl super::Inner {
    pub(super) async fn timer_loop(self: Arc<Self>) {
        loop {
            let next_due = {
                let state = self.state.lock().await;
                if state.shutdown {
                    return;
                }
                state
                    .jobs
                    .values()
                    .filter_map(|e| match e.job.state {
                        JobState::Scheduled { run_at_ms } => Some(run_at_ms),
                        _ => None,
                    })
                    .min()
            };
            let Some(due_ms) = next_due else {
                self.scheduler_notify.notified().await;
                continue;
            };
            let now = self.clock.now_ms();
            if due_ms <= now {
                super::JobService::from_inner(&self).tick_due().await;
                continue;
            }
            let wait_ms = u64::try_from((due_ms - now).clamp(1, 30_000)).unwrap_or(1_000);
            tokio::select! {
                () = tokio::time::sleep(Duration::from_millis(wait_ms)) => {}
                () = self.scheduler_notify.notified() => {}
            }
        }
    }

    fn fire_one_due(
        self: &Arc<Self>,
        state: &mut super::State,
        id: &str,
        due_ms: i64,
        now: i64,
        batch: &mut TickBatch,
    ) -> bool {
        let Some(entry) = state.jobs.get(id) else {
            return false;
        };
        let (kind, lane, priority, seq, schedule, cur_runs) = (
            entry.job.kind,
            entry.job.lane.clone(),
            entry.job.priority,
            entry.sequence,
            entry.job.schedule.clone(),
            entry.job.run_count,
        );
        let next_runs = cur_runs.saturating_add(1);
        let next_slot = schedule.as_ref().and_then(|s| {
            cron::next_due_after(s, now, due_ms, next_runs)
                .ok()
                .flatten()
        });

        match kind {
            JobKind::Prompt => {
                let entry = state.jobs.get_mut(id).expect("checked");
                entry.job.run_count = next_runs;
                entry.job.started_ms = Some(now);
                if let Some(next_ms) = next_slot {
                    entry.job.state = JobState::Scheduled { run_at_ms: next_ms };
                } else {
                    entry.job.state = JobState::Succeeded { exit: 0 };
                    entry.job.finished_ms = Some(now);
                    self.tokens.remove(id);
                }
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                batch.changed_events.push(snap.clone());
                batch.prompt_fires.push((snap, next_runs, due_ms));
            }
            JobKind::Command | JobKind::Deploy => {
                if let Ok(start) =
                    self.queue_runnable_job(state, id.to_owned(), &lane, priority, seq)
                {
                    if let Some(next_ms) = next_slot
                        && let Some(spec) = schedule
                    {
                        let src = &state.jobs.get(id).expect("checked").job;
                        batch.repeat_commands.push(RepeatCommand {
                            lane: lane.clone(),
                            job: NewJob {
                                kind,
                                command: src.command.clone(),
                                cwd: src.cwd.clone(),
                                priority,
                                owner_session: src.owner_session.clone(),
                                notify_session_id: src.notify_session_id.clone(),
                                notify_on_finish: src.notify_on_finish,
                                prompt: None,
                                reason: src.reason.clone(),
                                label: src.label.clone(),
                                tree_rev: None,
                                depends_on: Vec::new(),
                                hold: false,
                                schedule: Some(spec),
                            },
                            metadata: src.metadata.clone(),
                            run_at_ms: next_ms,
                            run_count: next_runs,
                        });
                    }
                    let entry = state.jobs.get_mut(id).expect("checked");
                    entry.job.run_count = next_runs;
                    entry.job.state = JobState::Queued;
                    let snap = entry.job.clone();
                    entry.sender.send_replace(snap.clone());
                    batch.changed_events.push(snap);
                    batch.wake_lanes.push((lane, start));
                } else {
                    // Lane queue is temporarily full: back off 1s so `timer_loop` sleeps instead of spinning.
                    let entry = state.jobs.get_mut(id).expect("checked");
                    entry.job.state = JobState::Scheduled {
                        run_at_ms: now.saturating_add(1_000),
                    };
                    let snap = entry.job.clone();
                    entry.sender.send_replace(snap.clone());
                    batch.changed_events.push(snap);
                    self.ensure_timer_started(state);
                    return false;
                }
            }
            JobKind::Restart => {
                let entry = state.jobs.get_mut(id).expect("checked");
                entry.job.run_count = next_runs;
                entry.job.state = JobState::PendingRestart;
                let snap = entry.job.clone();
                entry.sender.send_replace(snap.clone());
                batch.changed_events.push(snap);
                batch.restart_ids.push(id.to_owned());
            }
        }
        true
    }
}

impl super::JobService {
    /// Fires all [`JobState::Scheduled`] jobs whose `run_at_ms <= clock.now_ms()`.
    pub async fn tick_due(&self) -> usize {
        let now = self.inner.clock.now_ms();
        let mut fired_count = 0usize;
        let mut batch = TickBatch::default();

        {
            let mut state = self.inner.state.lock().await;
            if state.shutdown {
                return 0;
            }
            let mut due_ids: Vec<(i64, u64, String)> = state
                .jobs
                .iter()
                .filter_map(|(id, e)| match e.job.state {
                    JobState::Scheduled { run_at_ms } if run_at_ms <= now => {
                        Some((run_at_ms, e.sequence, id.clone()))
                    }
                    _ => None,
                })
                .collect();
            due_ids.sort();

            for (due_ms, _seq, id) in due_ids {
                if self
                    .inner
                    .fire_one_due(&mut state, &id, due_ms, now, &mut batch)
                {
                    fired_count += 1;
                }
            }

            let repeats = std::mem::take(&mut batch.repeat_commands);
            for repeat in repeats {
                if let Ok((scheduled, _, _)) = self.inner.insert_job(
                    &mut state,
                    &repeat.lane,
                    repeat.job,
                    None,
                    None,
                    now,
                    repeat.metadata,
                ) {
                    let snap = if let Some(entry) = state.jobs.get_mut(&scheduled.id) {
                        entry.job.run_count = repeat.run_count;
                        entry.job.state = JobState::Scheduled {
                            run_at_ms: repeat.run_at_ms,
                        };
                        let updated = entry.job.clone();
                        entry.sender.send_replace(updated.clone());
                        updated
                    } else {
                        scheduled
                    };
                    self.inner.ensure_timer_started(&mut state);
                    batch.changed_events.push(snap);
                }
            }
        }

        for snap in batch.changed_events {
            self.inner.events.changed(&snap);
        }
        for (job, run, due_ms) in batch.prompt_fires {
            self.inner.events.prompt_due(&job, run, due_ms);
        }
        for (lane, start) in batch.wake_lanes {
            self.inner.launch_or_wake_lane(&lane, start).await;
        }
        for rid in batch.restart_ids {
            let _ = self.trigger_pending_restart(&rid).await;
        }
        fired_count
    }
}
