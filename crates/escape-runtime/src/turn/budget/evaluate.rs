//! Policy evaluation: observed tool outcomes, decisions, and ceiling helpers.

use super::mission::MissionBudgetLimits;
use super::policy::BudgetPolicy;

/// Outcome of a single observed tool call, reduced to what the policy needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) enum Observation {
    Ok,
    Err(String),
    Other,
}

/// One observed tool call in the order it appeared in the step.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct ToolObservation {
    pub(in crate::turn) name: String,
    pub(in crate::turn) outcome: Observation,
}

/// Result of evaluating the policy for one step-limit boundary.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(in crate::turn) struct BudgetDecision {
    pub(in crate::turn) grant: Option<usize>,
    pub(in crate::turn) reason: &'static str,
}

impl BudgetDecision {
    fn deny(reason: &'static str) -> Self {
        Self {
            grant: None,
            reason,
        }
    }

    fn grant_with(reason: &'static str, steps: usize) -> Self {
        Self {
            grant: Some(steps),
            reason,
        }
    }
}

/// Policy-aware evaluator. First matching rule wins; every rule is fail-closed.
///
/// Thrash detection only inspects the trailing `2 * window` observations so
/// that a deep run with sequential, distinct failures and intermittent success
/// can still qualify as progress; a genuine thrash loop stays inside that
/// window and is still denied.
pub(in crate::turn) fn evaluate_with_policy(
    observations: &[ToolObservation],
    tool_calls: usize,
    grants: &[usize],
    initial_cap: usize,
    policy: &BudgetPolicy,
) -> BudgetDecision {
    if grants.len() >= policy.max_extensions {
        return BudgetDecision::deny("extension limit reached");
    }
    let granted: usize = grants.iter().copied().sum();
    if granted.saturating_add(policy.extension_steps)
        > initial_cap.saturating_mul(policy.ceiling_factor)
    {
        return BudgetDecision::deny("extension ceiling reached");
    }
    if tool_calls == 0 {
        return BudgetDecision::deny("no tool calls in this turn");
    }
    if is_thrashing(observations, policy) {
        return BudgetDecision::deny("repeated identical tool failure");
    }
    if !has_recent_success(observations, policy) {
        return BudgetDecision::deny("no recent successful tool call");
    }
    BudgetDecision::grant_with("recent tool progress", policy.extension_steps)
}

/// Mission-aware evaluator used only after the base policy could not grant.
///
/// It keeps every progress rule of the base policy (no tool calls, thrash
/// detection and recent success all fail closed) and bounds grants by the
/// mission epoch's `maxAutoExtensions` count and optional `maxSteps` cap. The
/// caller is responsible for confirming the mission has open plan nodes and
/// that the cap clears the policy extension floor.
pub(in crate::turn) fn evaluate_mission_extension(
    observations: &[ToolObservation],
    tool_calls: usize,
    mission_grants: usize,
    cap: usize,
    policy: &BudgetPolicy,
    limits: MissionBudgetLimits,
) -> BudgetDecision {
    if mission_grants >= limits.max_auto_extensions {
        return BudgetDecision::deny("mission extension limit reached");
    }
    if limits.max_steps.is_some_and(|max_steps| cap >= max_steps) {
        return BudgetDecision::deny("mission step cap reached");
    }
    if tool_calls == 0 {
        return BudgetDecision::deny("no tool calls in this turn");
    }
    if is_thrashing(observations, policy) {
        return BudgetDecision::deny("repeated identical tool failure");
    }
    if !has_recent_success(observations, policy) {
        return BudgetDecision::deny("no recent successful tool call");
    }
    let grant = limits
        .max_steps
        .map_or(policy.extension_steps, |max_steps| {
            policy.extension_steps.min(max_steps.saturating_sub(cap))
        });
    if grant == 0 {
        return BudgetDecision::deny("mission step cap reached");
    }
    BudgetDecision::grant_with("mission plan progress", grant)
}

fn is_thrashing(observations: &[ToolObservation], policy: &BudgetPolicy) -> bool {
    let recent = observations
        .len()
        .saturating_sub(policy.window.saturating_mul(2));
    for (index, observation) in observations.iter().enumerate().skip(recent) {
        let Observation::Err(message) = &observation.outcome else {
            continue;
        };
        let mut same = 1_usize;
        for other in observations.iter().skip(index + 1) {
            if other.name == observation.name
                && matches!(&other.outcome, Observation::Err(existing) if existing == message)
            {
                same += 1;
                if same >= policy.thrash_limit {
                    return true;
                }
            }
        }
    }
    false
}

fn has_recent_success(observations: &[ToolObservation], policy: &BudgetPolicy) -> bool {
    observations
        .iter()
        .rev()
        .take(policy.window)
        .any(|observation| observation.outcome == Observation::Ok)
}

/// True when `grants`, `cap`, and `initial_cap` leave room for an automatic
/// extension under `policy`.
pub(in crate::turn) fn can_extend_with_policy(
    grants: &[usize],
    initial_cap: usize,
    cap: usize,
    policy: &BudgetPolicy,
) -> bool {
    if cap < policy.min_cap || grants.len() >= policy.max_extensions {
        return false;
    }
    let granted: usize = grants.iter().copied().sum();
    granted.saturating_add(policy.extension_steps)
        <= initial_cap.saturating_mul(policy.ceiling_factor)
}

/// How many additional steps `initial_cap` may still receive under `policy`.
pub(in crate::turn) fn remaining_ceiling_with_policy(
    grants: &[usize],
    initial_cap: usize,
    policy: &BudgetPolicy,
) -> usize {
    if grants.len() >= policy.max_extensions {
        return 0;
    }
    let granted: usize = grants.iter().copied().sum();
    initial_cap
        .saturating_mul(policy.ceiling_factor)
        .saturating_sub(granted)
}
