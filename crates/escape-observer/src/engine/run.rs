//! The observer loop: the coalescing/rate-limit/escalation gate, the user-stop
//! guards, wake decisions and the model call. Timer ticks and forced checks
//! differ only by `force`.

use crate::clock::EngineNow;
use crate::input::{self, TreeRow};
use crate::registry::{MS_PER_SECOND, StripState};
use crate::verdict;

use super::ObserverEngine;
use super::budget::budget_from;
use super::notice::{ObserverRun, SkipReason};
use super::state::{MIN_OVERDUE_BACKOFF_MS, prune_all};
use super::wake::{is_strip_overdue, is_user_stopped_row};

enum Gate {
    Proceed,
    Skip(SkipReason),
    Escalated {
        reason: String,
        budget: super::BudgetState,
    },
}

impl ObserverEngine {
    /// Register a tool-call strip.
    pub fn observe_start(&self, strip: crate::registry::FlightStrip) {
        let root_id = strip.root_id.clone();
        let session_id = strip.session_id.clone();
        let tool_call_id = strip.tool_call_id.clone();
        let now = self.clock.mono_ms();
        self.registry.open(strip);
        self.with_root(&root_id, |state| {
            state.last_activity_ms = Some(now);
            state.progress_ms.insert(session_id, now);
            state.progress_ms.insert(tool_call_id.clone(), now);
            state.ladder_attempts.remove(&tool_call_id);
            state.last_repair_kind.remove(&tool_call_id);
            state.snoozed.remove(&tool_call_id);
            state.snooze_counts.remove(&tool_call_id);
        });
    }

    /// Settle a strip and update wake bookkeeping.
    pub fn observe_settle(&self, tool_call_id: &str, state: StripState, outcome: Option<&str>) {
        let previous = self.registry.strip(tool_call_id);
        if !self.registry.settle(tool_call_id, state, outcome) {
            return;
        }
        let Some(previous) = previous else { return };
        if previous.state != StripState::Running {
            return;
        }
        let now = self.clock.mono_ms();
        let root_id = previous.root_id;
        self.with_root(&root_id, |root| {
            root.last_activity_ms = Some(now);
            root.progress_ms.insert(previous.session_id.clone(), now);
            root.progress_ms.insert(previous.tool_call_id.clone(), now);
            root.ladder_attempts.remove(&previous.session_id);
            root.ladder_attempts.remove(&previous.tool_call_id);
            root.last_repair_kind.remove(&previous.tool_call_id);
            root.snoozed.remove(&previous.tool_call_id);
            root.snooze_counts.remove(&previous.tool_call_id);
            if state.is_failure() {
                root.pending_wake = true;
            }
            if state == StripState::Error {
                root.error_streak = root.error_streak.saturating_add(1);
                if root.error_streak >= 3 {
                    root.pending_wake = true;
                }
            } else {
                root.error_streak = 0;
            }
        });
    }

    /// Report host progress for a session and optional tool call.
    ///
    /// When `call_id` is `Some(id)`, only that specific call's snooze and
    /// ladder epoch are reset — sibling calls on the same session keep their
    /// deadlines and backoff intact.
    pub fn note_progress(&self, session_id: &str, call_id: Option<&str>) {
        let now = self.clock.mono_ms();
        let updated = self.registry.note_progress(session_id, call_id, now);
        let mut roots: Vec<String> = Vec::new();
        for strip in &updated {
            roots.push(strip.root_id.clone());
            self.with_root(&strip.root_id, |state| {
                state.snoozed.remove(&strip.tool_call_id);
                state.snooze_counts.remove(&strip.tool_call_id);
                state.ladder_attempts.remove(&strip.tool_call_id);
                state.last_repair_kind.remove(&strip.tool_call_id);
                if call_id.is_none() {
                    state.ladder_attempts.remove(&strip.session_id);
                    state.last_repair_kind.remove(&strip.session_id);
                }
                state.progress_ms.insert(strip.session_id.clone(), now);
                state.progress_ms.insert(strip.tool_call_id.clone(), now);
            });
        }
        roots.extend(self.registry.roots_for_session(session_id));
        roots.sort();
        roots.dedup();
        if roots.is_empty() {
            roots.push(session_id.to_owned());
        }
        for root_id in roots {
            self.with_root(&root_id, |state| {
                state.last_activity_ms = Some(now);
                state.progress_ms.insert(session_id.to_owned(), now);
                if let Some(call_id) = call_id {
                    state.progress_ms.insert(call_id.to_owned(), now);
                    state.ladder_attempts.remove(call_id);
                    state.last_repair_kind.remove(call_id);
                    state.snoozed.remove(call_id);
                    state.snooze_counts.remove(call_id);
                } else {
                    state.ladder_attempts.remove(session_id);
                    state.last_repair_kind.remove(session_id);
                }
            });
        }
    }

    /// Propagate child progress to an ancestor session WITHOUT masking or
    /// resetting unrelated local tool strips (`shell`, `grep`, `edit`, …) on
    /// that ancestor. Only wait-class strips (`subagent`/`roster`/`talk`/`job`/
    /// `lane`) and root activity clocks are refreshed.
    pub fn note_ancestor_progress(&self, session_id: &str) {
        let now = self.clock.mono_ms();
        let updated = self.registry.note_wait_progress(session_id, now);
        let mut roots: Vec<String> = Vec::new();
        for strip in &updated {
            roots.push(strip.root_id.clone());
            self.with_root(&strip.root_id, |state| {
                state.snoozed.remove(&strip.tool_call_id);
                state.snooze_counts.remove(&strip.tool_call_id);
                state.ladder_attempts.remove(&strip.tool_call_id);
                state.last_repair_kind.remove(&strip.tool_call_id);
                state.progress_ms.insert(strip.tool_call_id.clone(), now);
            });
        }
        roots.extend(self.registry.roots_for_session(session_id));
        roots.sort();
        roots.dedup();
        if roots.is_empty() {
            roots.push(session_id.to_owned());
        }
        for root_id in roots {
            self.with_root(&root_id, |state| {
                state.last_activity_ms = Some(now);
                state.progress_ms.insert(session_id.to_owned(), now);
            });
        }
    }

    /// Active resolved model reference reported by the attached observer model,
    /// falling back to `config.model`.
    #[must_use]
    pub fn resolved_model(&self) -> Option<String> {
        self.model
            .model_ref()
            .or_else(|| self.config().model.clone())
    }

    /// Trigger a live model reload on the attached observer model collaborator.
    pub fn refresh_model(&self) {
        self.model.refresh();
    }

    /// Set the root model/step/agent header fed to the next model call.
    pub fn set_root_context(&self, root_id: &str, context: crate::input::RootContext) {
        self.with_root(root_id, |state| state.root_context = context);
    }

    /// Record a host execution signal.
    pub fn note_host_event(&self, root_id: &str, flag: super::HostFlag) {
        use super::HostFlag;
        let now = self.clock.mono_ms();
        self.with_root(root_id, |root| {
            match flag {
                HostFlag::StepEvent => root.last_activity_ms = Some(now),
                HostFlag::ExecutionFailed | HostFlag::ExecutionInterrupted => {
                    root.pending_wake = true;
                    root.last_activity_ms = Some(now);
                }
                HostFlag::ExecutionInterruptedByUser => {
                    // Terminal for the observer: no wake, no re-raise.
                    root.pending_wake = false;
                    root.user_stopped = true;
                    root.last_activity_ms = Some(now);
                }
                HostFlag::ExecutionStarted => {
                    root.user_stopped = false;
                    root.last_activity_ms = Some(now);
                }
            }
            root.progress_ms.insert(root_id.to_owned(), now);
            root.ladder_attempts.remove(root_id);
        });
    }

    /// Earliest scheduled observer deadline for a root, if any strip runs.
    #[must_use]
    pub fn earliest_deadline(&self, root_id: &str) -> Option<i64> {
        self.registry.earliest_deadline(root_id)
    }

    /// Current repair budget for a root.
    #[must_use]
    pub fn budget(&self, root_id: &str) -> super::BudgetState {
        let now = self.clock.mono_ms();
        let cfg = self.config();
        self.with_root(root_id, |state| {
            prune_all(state, now, &cfg);
            budget_from(state, &cfg, now)
        })
    }

    /// Clear in-memory repair budget counters, snoozes, rate-limit history,
    /// and escalation latch for a root so supervision can resume cleanly on
    /// explicit operator request.
    #[must_use]
    pub fn reset_budget(&self, root_id: &str) -> super::BudgetState {
        let now = self.clock.mono_ms();
        let cfg = self.config();
        self.with_root(root_id, |state| {
            state.escalated = false;
            state.repairs.clear();
            state.target_repairs.clear();
            state.nudges.clear();
            state.inspects.clear();
            state.compacts.clear();
            state.ladder_attempts.clear();
            state.destructive_attempts.clear();
            state.last_repair_kind.clear();
            state.snoozed.clear();
            state.snooze_counts.clear();
            state.calls.clear();
            state.last_call_ms = None;
            state.last_unavailable_notice_ms = None;
            budget_from(state, &cfg, now)
        })
    }

    /// Timer-driven tick. Calls the model only when a wake condition holds.
    pub async fn tick(
        &self,
        root_id: &str,
        tree: Vec<TreeRow>,
        goal: Option<crate::goal::GoalSnapshot>,
    ) -> Option<ObserverRun> {
        self.run(root_id, tree, goal, false).await
    }

    /// Forced check (UI `POST /observer/check`). Bypasses wake conditions but
    /// still respects coalescing and budgets.
    pub async fn check_now(
        &self,
        root_id: &str,
        tree: Vec<TreeRow>,
        goal: Option<crate::goal::GoalSnapshot>,
    ) -> Option<ObserverRun> {
        self.run(root_id, tree, goal, true).await
    }

    #[allow(clippy::too_many_lines)]
    async fn run(
        &self,
        root_id: &str,
        tree: Vec<TreeRow>,
        goal: Option<crate::goal::GoalSnapshot>,
        force: bool,
    ) -> Option<ObserverRun> {
        let cfg = self.config();
        if !cfg.enabled {
            return None;
        }
        let now = EngineNow::from_clock(self.clock.as_ref());
        let goal_changed = self.with_root(root_id, |state| {
            let current = goal.as_ref().map(|goal| (goal.status, goal.rounds));
            let changed = current != state.last_goal
                && goal.as_ref().is_some_and(|goal| !goal.status.is_terminal());
            state.last_goal = current;
            changed
        });
        if goal_changed {
            self.with_root(root_id, |state| state.pending_wake = true);
        }

        // A user stop is terminal until the root actually runs again. The
        // durable signal lives on the tree rows (`interrupted` + `user`); the
        // host flag covers the window before that row is read back.
        let root_active = tree.iter().any(|row| {
            row.sid == root_id && matches!(row.state.as_str(), "busy" | "waiting_permission")
        });
        if root_active {
            self.with_root(root_id, |state| state.user_stopped = false);
        }
        let user_stopped = self.user_stopped(root_id, &tree);
        if user_stopped {
            // Terminal for both timer ticks and manual checks: a forced check
            // must never re-raise a session the user stopped.
            return None;
        }

        let active_strips = self.registry.active(root_id);
        let busy = tree
            .iter()
            .any(|row| matches!(row.state.as_str(), "busy" | "waiting_permission"));
        // Waiting on human permission approval, scheduled transient retries, or
        // a blocked goal is healthy waiting — never a silent stall.
        let actively_executing = tree.iter().any(|row| row.state == "busy");
        let waiting_on_human_or_retry = tree
            .iter()
            .any(|row| matches!(row.state.as_str(), "waiting_permission" | "retrying"))
            || goal
                .as_ref()
                .is_some_and(|g| g.status == crate::goal::GoalStatus::Blocked);
        let stall = actively_executing
            && !waiting_on_human_or_retry
            && active_strips.is_empty()
            && self.with_root(root_id, |state| {
                state.last_activity_ms.is_some_and(|last| {
                    now.mono_ms.saturating_sub(last) >= cfg.stall_seconds * MS_PER_SECOND
                })
            });
        let overdue_ids: Vec<(String, u32)> = self.with_root(root_id, |state| {
            state
                .snoozed
                .retain(|id, _| active_strips.iter().any(|strip| &strip.tool_call_id == id));
            state
                .snooze_counts
                .retain(|id, _| active_strips.iter().any(|strip| &strip.tool_call_id == id));
            active_strips
                .iter()
                .filter(|strip| is_strip_overdue(strip, &tree, now))
                .filter(|strip| {
                    state
                        .snoozed
                        .get(&strip.tool_call_id)
                        .is_none_or(|until| *until <= now.mono_ms)
                })
                .map(|strip| (strip.tool_call_id.clone(), strip.intervene_s))
                .collect()
        });
        let overdue = !overdue_ids.is_empty();
        let pending = self.with_root(root_id, |state| {
            state.pending_wake || state.error_streak >= 3
        });

        if !force
            && !overdue
            && !stall
            && !busy
            && active_strips.is_empty()
            && goal.as_ref().is_some_and(|goal| goal.status.is_terminal())
        {
            self.with_root(root_id, |state| {
                state.pending_wake = false;
                state.error_streak = 0;
            });
            return None;
        }

        if !force && !overdue && !pending && !goal_changed && !stall {
            return None;
        }

        let gate = self.with_root(root_id, |state| {
            prune_all(state, now.mono_ms, &cfg);
            if state.escalated {
                let root_used = u32::try_from(state.repairs.len()).unwrap_or(u32::MAX);
                if root_used < cfg.max_repairs_per_10min {
                    // The repair window rolled over: escalation is a budget
                    // state, not a permanent latch.
                    state.escalated = false;
                } else {
                    // Consume the wake so an escalated root does not re-enter
                    // this branch on every tick.
                    state.pending_wake = false;
                    state.error_streak = 0;
                    return Gate::Escalated {
                        reason: "repair budget exhausted".to_owned(),
                        budget: budget_from(state, &cfg, now.mono_ms),
                    };
                }
            }
            let calls = state.calls.len();
            let rate_limited = u32::try_from(calls).unwrap_or(u32::MAX) >= cfg.max_calls_per_min
                || state
                    .last_call_ms
                    .is_some_and(|last| now.mono_ms.saturating_sub(last) < cfg.min_interval_ms);
            if rate_limited {
                let reason = if u32::try_from(calls).unwrap_or(u32::MAX) >= cfg.max_calls_per_min {
                    SkipReason::RateLimited
                } else {
                    SkipReason::Coalesced
                };
                return Gate::Skip(reason);
            }
            state.pending_wake = false;
            state.error_streak = 0;
            state.last_call_ms = Some(now.mono_ms);
            state.calls.push(now.mono_ms);
            Gate::Proceed
        });

        match gate {
            Gate::Skip(reason) => return Some(ObserverRun::Skipped { reason }),
            Gate::Escalated { reason, budget } => {
                // A timer tick against an escalated root is not an evaluation:
                // report it only to explicit checks so hosts do not log one
                // escalation row per tick.
                if !force {
                    return None;
                }
                return Some(ObserverRun::Escalated { reason, budget });
            }
            Gate::Proceed => {}
        }

        let input = self.build_input(root_id, &tree, goal.as_ref(), now);
        let prompt = input::render(&input, cfg.max_input_tokens);
        let judge_result = self.model.judge(&prompt, &cfg).await;
        // Stamp overdue snoozes AFTER `model.judge` finishes using the current
        // monotonic clock so judge latency never shortens the backoff window,
        // and apply exponential backoff (1st check: clamped 60..120s; subsequent:
        // up to 240s) so persistent long-running calls do not spam the judge.
        if !overdue_ids.is_empty() {
            let after_mono = self.clock.mono_ms().max(now.mono_ms);
            self.with_root(root_id, |state| {
                for (id, intervene_s) in &overdue_ids {
                    let count = state.snooze_counts.entry(id.clone()).or_insert(0);
                    *count = count.saturating_add(1);
                    let base = (i64::from(*intervene_s) * MS_PER_SECOND)
                        .clamp(MIN_OVERDUE_BACKOFF_MS, 120_000);
                    let backoff = if *count <= 1 {
                        base
                    } else {
                        base.saturating_mul(2).min(240_000)
                    };
                    state
                        .snoozed
                        .insert(id.clone(), after_mono.saturating_add(backoff));
                }
            });
        }
        let text = match judge_result {
            Ok(text) => text,
            Err(error) => {
                let reason = error.to_string();
                self.notify_unavailable(root_id, &reason);
                return Some(ObserverRun::Unavailable { reason });
            }
        };
        let verdict = match verdict::parse_verdict(&text, &cfg) {
            Ok(verdict) => verdict,
            Err(error) => {
                let reason = error.to_string();
                self.notify_unavailable(root_id, &reason);
                return Some(ObserverRun::Unavailable { reason });
            }
        };
        let apply_now = EngineNow::from_clock(self.clock.as_ref());
        Some(
            self.apply(root_id, &tree, goal.as_ref(), &verdict, apply_now)
                .await,
        )
    }

    /// True when the root is stopped by the user.
    ///
    /// A root `interrupted` row with `idle_reason=user` counts (not child
    /// timeouts or sibling interruptions), and the in-memory host flag is
    /// OR-ed in so a stop is honored even before the durable row is visible to
    /// this tick.
    pub(super) fn user_stopped(&self, root_id: &str, tree: &[TreeRow]) -> bool {
        let durable = tree
            .iter()
            .any(|row| row.sid == root_id && is_user_stopped_row(row));
        durable || self.with_root(root_id, |state| state.user_stopped)
    }

    /// True when `target` (or any ancestor of `target` in `tree`) is a
    /// user-stopped session (`docs/08` §5).
    pub(super) fn is_stopped_target(&self, root_id: &str, target: &str, tree: &[TreeRow]) -> bool {
        if target.is_empty() {
            return false;
        }
        let mut cursor = Some(target);
        for _ in 0..128 {
            let Some(sid) = cursor else {
                break;
            };
            if let Some(row) = tree.iter().find(|row| row.sid == sid) {
                if is_user_stopped_row(row) {
                    return true;
                }
                cursor = row.parent.as_deref();
                continue;
            }
            if sid == root_id && self.with_root(root_id, |state| state.user_stopped) {
                return true;
            }
            break;
        }
        false
    }

    pub(super) fn notify_unavailable(&self, root_id: &str, reason: &str) {
        let now = self.clock.mono_ms();
        let cfg = self.config();
        let allowed = self.with_root(root_id, |state| {
            if state
                .last_unavailable_notice_ms
                .is_some_and(|last| now.saturating_sub(last) < cfg.unavailable_notice_interval_ms)
            {
                return false;
            }
            state.last_unavailable_notice_ms = Some(now);
            true
        });
        if allowed {
            self.notifier.notify(super::ObserverNotice::Unavailable {
                root_id: root_id.to_owned(),
                reason: reason.to_owned(),
            });
        }
    }

    pub(super) fn with_root<T>(
        &self,
        root_id: &str,
        f: impl FnOnce(&mut super::state::RootState) -> T,
    ) -> T {
        let mut map = self.state.lock();
        f(map.entry(root_id.to_owned()).or_default())
    }
}
