//! Repair budget accounting: the per-root and per-target snapshot plus the
//! derivation of that snapshot from [`RootState`].

use serde::{Deserialize, Serialize};

use crate::config::ObserverConfig;

use super::state::RootState;

/// Per-target repair usage.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TargetBudget {
    /// Target id.
    pub target: String,
    /// Repairs in the current window.
    pub used: u32,
    /// Per-target limit.
    pub limit: u32,
}

/// Repair budget snapshot for one root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BudgetState {
    /// Repairs used in the current window.
    pub root_used: u32,
    /// Per-root limit.
    pub root_limit: u32,
    /// Per-target usage.
    pub targets: Vec<TargetBudget>,
    /// True when the root-level repair budget is exhausted (escalated).
    ///
    /// A single target reaching `max_repairs_per_target_10min` while the root
    /// still has budget left sets [`BudgetState::target_exhausted`] instead of
    /// flipping this flag, matching `apply_repair`'s escalation contract.
    pub exhausted: bool,
    /// True when at least one individual target hit `max_repairs_per_target_10min`.
    #[serde(default)]
    pub target_exhausted: bool,
    /// Rolling budget window length in milliseconds.
    #[serde(default)]
    pub window_ms: i64,
    /// Remaining milliseconds until the oldest in-window repair ages out, when
    /// at least one repair is active in the window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_reset_ms: Option<i64>,
}

pub(super) fn budget_from(state: &RootState, cfg: &ObserverConfig, now: i64) -> BudgetState {
    let root_used = u32::try_from(state.repairs.len()).unwrap_or(u32::MAX);
    let mut targets: Vec<TargetBudget> = state
        .target_repairs
        .iter()
        .filter(|(_, repairs)| !repairs.is_empty())
        .map(|(target, repairs)| TargetBudget {
            target: target.clone(),
            used: u32::try_from(repairs.len()).unwrap_or(u32::MAX),
            limit: cfg.max_repairs_per_target_10min,
        })
        .collect();
    targets.sort_by(|left, right| left.target.cmp(&right.target));
    let root_exhausted = state.escalated || root_used >= cfg.max_repairs_per_10min;
    let target_exhausted = targets
        .iter()
        .any(|target| target.used >= cfg.max_repairs_per_target_10min);
    let oldest = if root_exhausted {
        state.repairs.iter().copied().min()
    } else {
        state
            .repairs
            .iter()
            .copied()
            .chain(
                state
                    .target_repairs
                    .values()
                    .flat_map(|rows| rows.iter().copied()),
            )
            .min()
    };
    let next_reset_ms = oldest.map(|ts| {
        let elapsed = now.saturating_sub(ts).max(0);
        cfg.budget_window_ms.saturating_sub(elapsed).max(0)
    });
    BudgetState {
        root_used,
        root_limit: cfg.max_repairs_per_10min,
        targets,
        exhausted: root_exhausted,
        target_exhausted,
        window_ms: cfg.budget_window_ms,
        next_reset_ms,
    }
}
