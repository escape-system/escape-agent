//! Capability Broker and single PDP (`docs/34-mission-runtime.md` §5.2).

pub mod acp;
mod actions;
mod delegation;
mod denial;
pub mod egress;
mod manifest;
mod parse;
mod pdp;
mod plan;
mod profile;
mod rules;
mod target;
pub mod tools;
mod types;

#[cfg(test)]
mod tests;

pub use actions::tool_action;
pub use egress::{
    EgressDestination, EgressDirection, EgressReport, detect_egress_direction,
    extract_egress_destinations, inspect_tool_egress,
};
pub use manifest::WorkspaceManifestPolicy;
pub use types::{
    CORE_ACTIONS, CapabilityDelegationLayer, CapabilityDenial, CapabilityIntent,
    EffectiveCapabilityProfile, PdpDecision, PolicyContext, is_core_action, parse_action,
};

pub(crate) use actions::normalize_tool_name;
pub(crate) use delegation::{CapabilityInputError, parse_capabilities_input, record_delegation};
pub(crate) use egress::record_egress_telemetry;
pub(crate) use pdp::{evaluate_pdp, rules_allow_all};
pub(crate) use profile::{load_profile_or_default, profile_for_session, root_tools_mode_for};
pub(crate) use target::{
    canonical_target_and_external, first_trimmed, inside, permission_target, trimmed_field,
};

pub(crate) use denial::{
    append_denial_suffix, denied_by_complex_orchestrator_tool, denied_by_complex_side_effect,
    denied_by_shell_guard, denied_by_user, denied_permission, policy_error_kind, policy_metadata,
    policy_tool_error, shell_guard_denial,
};
pub(crate) use plan::{has_resource_scoped_allow, job_permission_plan};
pub(crate) use rules::RuleView;
pub(crate) use tools::tool_visible_with_profile;
