//! Deterministic step-budget extension policy.
//!
//! When a turn reaches its step limit the runtime may grant a bounded number of
//! extra steps, but only when the in-memory tool evidence shows real progress.
//! No model call, no IO, no clock: the decision is a pure function of observed
//! tool outcomes so it is reproducible and replay-safe.
//!
//! See `docs/29-step-budget.md` for the policy rationale and the observability
//! contract.

mod evaluate;
mod mission;
mod observe;
mod policy;

#[cfg(test)]
mod tests;

pub(super) use evaluate::{
    can_extend_with_policy, evaluate_mission_extension, evaluate_with_policy,
    remaining_ceiling_with_policy,
};
#[allow(unused_imports)]
pub(in crate::turn) use mission::plan_node_is_open;
pub(in crate::turn) use mission::{
    MissionBudgetLimits, MissionExtensionContext, SessionExecutionMissionStepExtended,
};
pub(crate) use policy::BudgetPolicy;
// Kept at the original module path even though callers infer it from
// `evaluate_with_policy`'s return type.
#[allow(unused_imports)]
pub(super) use evaluate::BudgetDecision;
// Kept at the original module path even though only this module's tests name it.
#[allow(unused_imports)]
pub(super) use evaluate::Observation;
pub(super) use evaluate::ToolObservation;
pub(super) use observe::observe;
// Kept at the original module path even though only `policy` and its tests use them.
#[allow(unused_imports)]
pub(super) use policy::{
    CEILING_FACTOR, EXTENSION_STEPS, MAX_EXTENSIONS, MIN_CAP_FOR_EXTENSION, THRASH_LIMIT, WINDOW,
};
