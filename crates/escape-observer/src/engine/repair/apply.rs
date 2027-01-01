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
}
