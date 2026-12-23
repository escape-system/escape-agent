//! Repair reservation (budget) plus validation and execution of one repair.
//!
//! Destructive repairs follow the non-destructive ladder (`docs/34` §4.4.2):
//! they are accepted only after a hard no-progress window strictly larger than
//! the target's `intervene_s`, a recorded non-destructive attempt
//! (`notify`/`steer`/`requeue`/`checkpoint`) for the same target/epoch (or an
//! explicitly configured expired hard deadline), never against a parent or
//! coordinator with active descendants, and never duplicated inside the
//! budget window.

use std::collections::HashSet;
use std::time::Duration;

use crate::input::TreeRow;
use crate::registry::{FlightStrip, StripState};
use crate::verdict::{ObserverVerdict, RepairKind};

use super::ObserverEngine;
use super::budget::budget_from;
use super::notice::{ObserverNotice, ObserverRun, RepairOutcome};
use super::state::prune_all;

/// Whether `session_id` has any busy/waiting child or deeper descendant.
fn has_active_descendant(tree: &[TreeRow], session_id: &str) -> bool {
    let mut frontier = vec![session_id.to_owned()];
    let mut seen = HashSet::new();
    seen.insert(session_id.to_owned());
    while let Some(parent) = frontier.pop() {
        for row in tree {
            if row.parent.as_deref() == Some(parent.as_str()) && seen.insert(row.sid.clone()) {
                if matches!(row.state.as_str(), "busy" | "waiting_permission") {
                    return true;
                }
                frontier.push(row.sid.clone());
            }
        }
    }
    false
}

enum Reserve {
    Ok {
        used: u32,
        left: u32,
    },
    TargetExhausted,
    Exhausted {
        reason: String,
        budget: super::BudgetState,
    },
}

/// What the host said about one repair.
///
/// A repair is only [`Receipt::Applied`] when the host confirmed it performed
/// the command. Absence of an answer is [`Receipt::Unconfirmed`] — never
/// success, because a success reported without a receipt is exactly the
/// defect this type exists to remove.
enum Receipt {
    /// The host performed the repair.
    Applied(RepairOutcome),
    /// The host answered and refused (catalog-unknown model, nothing to
    /// cancel, …).
    Refused(String),
    /// The target settled or changed state while the judge call was in flight;
    /// nothing was repaired and the budget reservation is returned cleanly.
    Stale(String),
    /// The host gave no usable answer: executor error, dropped reply channel
    /// or a receipt that never arrived inside `repair_ack_timeout_ms`.
    Unconfirmed(String),
}

impl ObserverEngine {
    /// Ask the host to apply the repair and wait for its receipt.
    ///
    /// The wait is bounded by [`crate::ObserverConfig::repair_ack_timeout_ms`]
    /// so a host that never answers cannot hang the observer tick, and it can
    /// never be mistaken for success.
    async fn repair_receipt(&self, verdict: &ObserverVerdict) -> Receipt {
        let answer = self.executor.apply(verdict);
        let timeout_ms = self.config().repair_ack_timeout_ms;
        let answer = if timeout_ms > 0 {
            let budget = Duration::from_millis(u64::try_from(timeout_ms).unwrap_or(u64::MAX));
            match tokio::time::timeout(budget, answer).await {
                Ok(answer) => answer,
                Err(_elapsed) => {
                    return Receipt::Unconfirmed(format!(
                        "repair receipt timed out after {timeout_ms} ms; \
                         the host never confirmed the repair"
                    ));
                }
            }
        } else {
            answer.await
        };
        match answer {
            Ok(outcome) if outcome.applied => Receipt::Applied(outcome),
            Ok(outcome) => {
                let detail = outcome.detail.unwrap_or_else(|| {
                    "the host did not apply the repair and gave no reason".to_owned()
                });
                if detail.starts_with("[stale]") {
                    Receipt::Stale(detail)
                } else {
                    Receipt::Refused(detail)
                }
            }
            Err(error) => Receipt::Unconfirmed(error.to_string()),
        }
    }

    /// Return a reservation for a repair that was never performed.
    ///
    /// An unsupported or unanswered executor must not drain the budget and
    /// escalate the root on its own, and a repair that did not happen must not
    /// leave a compaction cooldown or duplicate-destructive record behind.
    fn release_reservation(
        &self,
        root_id: &str,
        target: &str,
        target_keys: &[String],
        kind: RepairKind,
        now: i64,
    ) {
        self.with_root(root_id, |state| {
            if let Some(position) = state.repairs.iter().rposition(|at| *at == now) {
                state.repairs.remove(position);
            }
            if let Some(repairs) = state.target_repairs.get_mut(target)
                && let Some(position) = repairs.iter().rposition(|at| *at == now)
            {
                repairs.remove(position);
            }
            for key in target_keys {
                if let Some(attempts) = state.destructive_attempts.get_mut(&(key.clone(), kind))
                    && let Some(position) = attempts.iter().rposition(|at| *at == now)
                {
                    attempts.remove(position);
                }
            }
            state
                .destructive_attempts
                .retain(|_, attempts| !attempts.is_empty());
            if kind == RepairKind::CompactContext {
                state.compacts.remove(target);
            }
        });
    }

    /// Target keys for ladder/dedupe bookkeeping: the verdict target plus the
    /// resolved strip's tool-call id and session id when distinguishable.
    fn target_keys(&self, target: &str) -> Vec<String> {
        let mut keys = vec![target.to_owned()];
        if let Some(strip) = self.registry.strip(target) {
            if !strip.tool_call_id.is_empty() && !keys.contains(&strip.tool_call_id) {
                keys.push(strip.tool_call_id);
            }
            if !strip.session_id.is_empty() && !keys.contains(&strip.session_id) {
                keys.push(strip.session_id);
            }
        }
        keys
    }

    /// Running strip matching a tool-call id or session id under `root_id`.
    fn running_strip_for_target(&self, root_id: &str, target: &str) -> Option<FlightStrip> {
        if let Some(strip) = self.registry.strip(target)
            && strip.state == StripState::Running
        {
            return Some(strip);
        }
        self.registry
            .active(root_id)
            .into_iter()
            .find(|strip| strip.tool_call_id == target || strip.session_id == target)
    }

    /// Drop the compaction cooldown for a compaction the host refused.
    ///
    /// The attempt stays charged (a repair the host will never accept must run
    /// out of budget instead of being re-proposed on every tick), but nothing
    /// was compacted, so the next real compaction must not be blocked.
    fn clear_compact_cooldown(&self, root_id: &str, target: &str, kind: RepairKind) {
        if kind == RepairKind::CompactContext {
            self.with_root(root_id, |state| {
                state.compacts.remove(target);
            });
        }
    }

    /// Canonical per-target budget key: if `target` names a running strip (or a
    /// session with a single running strip), normalize to that strip's
    /// `tool_call_id` so alternating `call_id` and `session_id` cannot bypass
    /// `max_repairs_per_target_10min`.
    fn canonical_budget_target(&self, root_id: &str, target: &str) -> String {
        if let Some(strip) = self.registry.strip(target)
            && !strip.tool_call_id.is_empty()
            && (strip.tool_call_id == target || strip.state == StripState::Running)
        {
            return strip.tool_call_id;
        }
        let session_active: Vec<FlightStrip> = self
            .registry
            .active(root_id)
            .into_iter()
            .filter(|s| s.session_id == target)
            .collect();
        if session_active.len() == 1 && !session_active[0].tool_call_id.is_empty() {
            return session_active[0].tool_call_id.clone();
        }
        target.to_owned()
    }

    #[allow(clippy::too_many_lines)]
    pub(super) async fn apply_repair(
        &self,
        root_id: &str,
        tree: &[TreeRow],
        verdict: &ObserverVerdict,
        now: i64,
    ) -> ObserverRun {
        let target = verdict.target.clone().unwrap_or_default();
        let kind = match self.validate_repair(root_id, tree, verdict, &target, now) {
            Ok(kind) => kind,
            Err(reason) => {
                return ObserverRun::Rejected {
                    action: verdict.action,
                    reason,
                };
            }
        };
        let target_keys = self.target_keys(&target);
        let budget_target = self.canonical_budget_target(root_id, &target);

        let cfg = self.config();
        let reserve = self.with_root(root_id, |state| {
            prune_all(state, now, &cfg);
            let root_used = u32::try_from(state.repairs.len()).unwrap_or(u32::MAX);
            let target_used = u32::try_from(
                state
                    .target_repairs
                    .get(&budget_target)
                    .map_or(0, std::vec::Vec::len),
            )
            .unwrap_or(u32::MAX);
            let root_exhausted = state.escalated || root_used >= cfg.max_repairs_per_10min;
            let target_exhausted = target_used >= cfg.max_repairs_per_target_10min;
            if root_exhausted || target_exhausted {
                // Only the root budget escalates the whole tree; one exhausted
                // target is a rejected repair and must not stop supervision of
                // every other session under the root.
                if !root_exhausted {
                    return Reserve::TargetExhausted;
                }
                state.escalated = true;
                return Reserve::Exhausted {
                    reason: "repair budget for this root is exhausted".to_owned(),
                    budget: budget_from(state, &cfg, now),
                };
            }
            state.repairs.push(now);
            state
                .target_repairs
                .entry(budget_target.clone())
                .or_default()
                .push(now);
            if kind == RepairKind::CompactContext {
                state.compacts.insert(target.clone(), now);
            }
            if kind.is_destructive() {
                for key in &target_keys {
                    state
                        .destructive_attempts
                        .entry((key.clone(), kind))
                        .or_default()
                        .push(now);
                }
            }
            Reserve::Ok {
                used: root_used.saturating_add(1),
                left: cfg
                    .max_repairs_per_10min
                    .saturating_sub(root_used.saturating_add(1)),
            }
        });

        let (used, left) = match reserve {
            Reserve::Ok { used, left } => (used, left),
            Reserve::TargetExhausted => {
                return ObserverRun::Rejected {
                    action: verdict.action,
                    reason: "repair budget for this target is exhausted".to_owned(),
                };
            }
            Reserve::Exhausted { reason, budget } => {
                self.notifier.notify(ObserverNotice::Escalated {
                    root_id: root_id.to_owned(),
                    reason: reason.clone(),
                    budget: budget.clone(),
                });
                return ObserverRun::Escalated { reason, budget };
            }
        };

        match self.repair_receipt(verdict).await {
            // The host confirmed it performed the repair: only now may the
            // audit row and `observer.repaired` be published, because the host
            // notifier writes them from this notice.
            Receipt::Applied(outcome) => {
                self.with_root(root_id, |state| {
                    if kind.is_ladder_non_destructive() {
                        for key in &target_keys {
                            state
                                .ladder_attempts
                                .entry(key.clone())
                                .or_default()
                                .push(now);
                        }
                    }
                    state
                        .last_repair_kind
                        .insert(budget_target.clone(), (kind, now));
                    for key in &target_keys {
                        state.last_repair_kind.insert(key.clone(), (kind, now));
                    }
                });
                self.notifier.notify(ObserverNotice::Repaired {
                    root_id: root_id.to_owned(),
                    target,
                    kind,
                    reason: verdict.reason.clone(),
                    attempt: used,
                    budget_left: left,
                });
                ObserverRun::Repair {
                    verdict: verdict.clone(),
                    outcome,
                }
            }
            // The target settled while the judge call was in flight: release
            // the reservation cleanly without charging budget or alarming UI.
            Receipt::Stale(reason) => {
                self.release_reservation(root_id, &budget_target, &target_keys, kind, now);
                ObserverRun::Rejected {
                    action: verdict.action,
                    reason,
                }
            }
            // The host answered and refused. The attempt is still charged: a
            // permanently impossible repair (for example a model the catalog
            // cannot run) must run out of budget and escalate instead of being
            // proposed on every tick forever. Nothing is published as repaired.
            Receipt::Refused(reason) => {
                // Nothing was compacted, so do not hold the cooldown.
                self.clear_compact_cooldown(root_id, &target, kind);
                self.notifier.notify(ObserverNotice::RepairFailed {
                    root_id: root_id.to_owned(),
                    target,
                    kind,
                    reason: reason.clone(),
                });
                ObserverRun::Rejected {
                    action: verdict.action,
                    reason,
                }
            }
            // No usable answer. Nothing was repaired and the reserve is
            // returned, so an unavailable host cannot escalate the root on its
            // own. This is reported as a failure, never as a repair.
            Receipt::Unconfirmed(reason) => {
                self.release_reservation(root_id, &budget_target, &target_keys, kind, now);
                self.notifier.notify(ObserverNotice::RepairFailed {
                    root_id: root_id.to_owned(),
                    target,
                    kind,
                    reason: reason.clone(),
                });
                ObserverRun::Unavailable { reason }
            }
        }
    }

    #[allow(clippy::too_many_lines)]
    fn validate_repair(
        &self,
        root_id: &str,
        tree: &[TreeRow],
        verdict: &ObserverVerdict,
        target: &str,
        now: i64,
    ) -> Result<RepairKind, String> {
        let kind = verdict
            .repair
            .as_ref()
            .and_then(|repair| repair.kind)
            .ok_or_else(|| "repair object has no kind".to_owned())?;
        if target.is_empty() {
            return Err("repair requires a target".to_owned());
        }
        if matches!(kind, RepairKind::RestartSubagent | RepairKind::Repost)
            && self.is_stopped_target(root_id, target, tree)
        {
            return Err("session stopped by the user".to_owned());
        }
        if kind == RepairKind::RestartSubagent {
            if target == root_id {
                return Err("restart_subagent cannot target the root session".to_owned());
            }
            match tree.iter().find(|row| row.sid == target) {
                Some(_) => {}
                None => {
                    return Err(format!(
                        "restart_subagent requires a known child session: {target}"
                    ));
                }
            }
        }
        match kind {
            RepairKind::RetryTool => {
                let strip =
                    self.registry
                        .strip(target)
                        .or_else(|| {
                            self.registry.recent(root_id, 32).into_iter().find(|strip| {
                                strip.session_id == target && strip.state.is_failure()
                            })
                        })
                        .ok_or_else(|| format!("unknown tool call target: {target}"))?;
                if !strip.state.is_failure() {
                    return Err("retry_tool requires a failed tool call".to_owned());
                }
                if !strip.retryable {
                    return Err("retry_tool refused: the tool call is not idempotent".to_owned());
                }
            }
            RepairKind::Notify | RepairKind::Steer => {
                // Re-check strip liveness after `model.judge`: if the target is
                // a tool call that already settled, drop cleanly instead of
                // sending a stale note or charging repair budget.
                if let Some(strip) = self.registry.strip(target)
                    && strip.tool_call_id == target
                    && strip.state != StripState::Running
                {
                    return Err(format!(
                        "[stale] {} skipped: tool call {target} already settled ({:?})",
                        kind.as_str(),
                        strip.state
                    ));
                }
                // Suppress repeated identical-stage `notify` or `steer` on the
                // same target within the current progress epoch (prevents
                // reworded LLM notes from burning 2/2 target budget).
                let budget_target = self.canonical_budget_target(root_id, target);
                let duplicate_stage = self.with_root(root_id, |state| {
                    state
                        .last_repair_kind
                        .get(&budget_target)
                        .is_some_and(|(prev, at)| {
                            *prev == kind
                                && now.saturating_sub(*at) < self.config().budget_window_ms
                        })
                });
                if duplicate_stage {
                    return Err(format!(
                        "duplicate {} suppressed for {target} in current progress epoch; wait or escalate to next ladder step",
                        kind.as_str()
                    ));
                }
            }
            RepairKind::Checkpoint | RepairKind::RestartSubagent => {}
            RepairKind::Repost => {
                if tree.iter().any(|row| {
                    row.sid == target
                        && matches!(
                            row.state.as_str(),
                            "busy" | "waiting_permission" | "retrying"
                        )
                }) {
                    return Err(format!(
                        "[stale] repost skipped: session {target} is not idle"
                    ));
                }
            }
            RepairKind::Requeue => {
                if let Some(strip) = self.registry.strip(target) {
                    if strip.tool_call_id == target && !strip.state.is_failure() {
                        return Err(format!(
                            "requeue requires a failed tool call: {target} is {:?}",
                            strip.state
                        ));
                    }
                    if !strip.retryable {
                        return Err("requeue refused: the tool call is not idempotent".to_owned());
                    }
                } else if target != root_id && !tree.iter().any(|row| row.sid == target) {
                    return Err(format!("unknown requeue target: {target}"));
                }
            }
            RepairKind::CancelTool => {
                let strip = self
                    .registry
                    .strip(target)
                    .or_else(|| {
                        self.registry
                            .active(root_id)
                            .into_iter()
                            .find(|strip| strip.session_id == target)
                    })
                    .ok_or_else(|| format!("unknown tool call target: {target}"))?;
                if strip.state != StripState::Running {
                    return Err("cancel_tool requires a running tool call".to_owned());
                }
                if strip.tool == "subagent" {
                    return Err(
                        "cancel_tool is not allowed on subagent; restart instead".to_owned()
                    );
                }
            }
            RepairKind::CompactContext => {
                let last = self.with_root(root_id, |state| state.compacts.get(target).copied());
                if last.is_some_and(|last| {
                    now.saturating_sub(last) < self.config().compact_cooldown_ms
                }) {
                    return Err("compact_context is cooling down for this target".to_owned());
                }
            }
            RepairKind::SwitchModel => {
                if self.config().escalation_model.is_none() {
                    return Err("switch_model requires observer.escalation_model".to_owned());
                }
            }
            RepairKind::RequestBudgetExtension => {
                // A budget request only makes sense for a session that is
                // currently executing work under this root. The repair
                // reservation above is the only rate limit: a grant is a
                // turn-loop decision, not a second independent budget.
                if !tree.iter().any(|row| {
                    row.sid == target && (row.state == "busy" || row.state == "waiting_permission")
                }) {
                    return Err(format!(
                        "budget extension requires a busy session: {target}"
                    ));
                }
            }
        }
        if kind.is_destructive() {
            self.validate_destructive(root_id, tree, target, kind, now)?;
        }
        Ok(kind)
    }

    /// Validate the destructive-repair ladder preconditions.
    #[allow(clippy::too_many_lines)]
    fn validate_destructive(
        &self,
        root_id: &str,
        tree: &[TreeRow],
        target: &str,
        kind: RepairKind,
        now: i64,
    ) -> Result<(), String> {
        let target_strip = self.running_strip_for_target(root_id, target);
        // (c) A parent/coordinator with active children must never be
        // cancelled or restarted; target the offending child instead.
        if matches!(kind, RepairKind::CancelTool | RepairKind::RestartSubagent) {
            let session_id = target_strip
                .as_ref()
                .map(|strip| strip.session_id.clone())
                .filter(|session| !session.is_empty())
                .or_else(|| {
                    self.registry
                        .strip(target)
                        .filter(|strip| strip.tool_call_id == target)
                        .map(|strip| strip.session_id)
                })
                .or_else(|| {
                    tree.iter()
                        .find(|row| row.sid == target)
                        .map(|row| row.sid.clone())
                })
                .unwrap_or_else(|| target.to_owned());
            if has_active_descendant(tree, &session_id) {
                return Err(format!(
                    "cannot cancel {target}: session {session_id} has active child/descendant sessions; only the offending child may be targeted"
                ));
            }
        }

        // Duplicate destructive repairs inside the budget window are suppressed
        // (idempotent per target/kind).
        let keys = self.target_keys(target);
        let duplicate = self.with_root(root_id, |state| {
            keys.iter().any(|key| {
                state
                    .destructive_attempts
                    .get(&(key.clone(), kind))
                    .is_some_and(|attempts| {
                        attempts
                            .iter()
                            .any(|at| now.saturating_sub(*at) < self.config().budget_window_ms)
                    })
            })
        });
        if duplicate {
            return Err(format!(
                "duplicate destructive repair suppressed: {} on {target}",
                kind.as_str()
            ));
        }

        // (a) No progress for a hard window strictly larger than intervene_s.
        let is_tool_target = target_strip
            .as_ref()
            .is_some_and(|strip| strip.tool_call_id == target);
        let session_target = target_strip
            .as_ref()
            .map(|strip| strip.session_id.clone())
            .or_else(|| {
                tree.iter()
                    .find(|row| row.sid == target)
                    .map(|row| row.sid.clone())
            })
            .or_else(|| self.registry.strip(target).map(|strip| strip.session_id))
            .unwrap_or_else(|| target.to_owned());
        let (silence_ms, intervene_s) = if kind == RepairKind::CancelTool || is_tool_target {
            match target_strip.as_ref() {
                Some(strip) => (strip.progress_elapsed_mono_ms(now), Some(strip.intervene_s)),
                None => (0, None),
            }
        } else {
            let intervene_s = target_strip.as_ref().map(|strip| strip.intervene_s);
            let progress_at = self.with_root(root_id, |state| {
                state
                    .progress_ms
                    .get(&session_target)
                    .copied()
                    .or_else(|| state.progress_ms.get(target).copied())
            });
            let silence = if let Some(at) = progress_at {
                now.saturating_sub(at).max(0)
            } else if let Some(strip) = target_strip.as_ref() {
                strip.progress_elapsed_mono_ms(now)
            } else {
                0
            };
            (silence, intervene_s)
        };
        let cfg = self.config();
        let hard_ms = cfg.hard_no_progress_ms(intervene_s);
        // `compact_context` is useful precisely while an active session nears
        // its context limit; requiring 120 s of silence defeats it.
        if kind != RepairKind::CompactContext && silence_ms < hard_ms {
            return Err(format!(
                "destructive repair {} rejected: target {target} progressed within the hard no-progress window ({silence_ms} ms < {hard_ms} ms)",
                kind.as_str()
            ));
        }

        // (b) A non-destructive ladder attempt must be recorded for the same
        // target/epoch, unless an explicitly configured hard deadline expired.
        // `compact_context` is exempt so active high-pressure sessions can
        // compact without wasting a fake prior `notify`.
        let deadline_expired = cfg
            .hard_deadline_ms()
            .is_some_and(|deadline| silence_ms >= deadline);
        let has_attempt = self.with_root(root_id, |state| {
            keys.iter().any(|key| {
                state.ladder_attempts.get(key).is_some_and(|attempts| {
                    attempts
                        .iter()
                        .any(|at| now.saturating_sub(*at) < cfg.budget_window_ms)
                })
            })
        });
        if kind != RepairKind::CompactContext && !deadline_expired && !has_attempt {
            return Err(format!(
                "destructive repair {} rejected: requires a prior non-destructive attempt (notify/steer/requeue/checkpoint) for {target} or an expired hard deadline",
                kind.as_str()
            ));
        }
        Ok(())
    }
}
