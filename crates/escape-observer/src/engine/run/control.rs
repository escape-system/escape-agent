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
}
