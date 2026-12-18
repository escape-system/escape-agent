//! Computed tool-list visibility from the effective capability profile
//! (`docs/34-mission-runtime.md` §5.2.3).

use escape_types::CapabilityAction;

use super::actions::normalize_tool_name;
use super::types::{EffectiveCapabilityProfile, is_core_action};

/// Capability action required for a tool to be listed at all (resource-scoped
/// grants stay visible and are enforced per call). `shell`/`job`/`lane` stay
/// listed and gate each parsed call; orchestration/plan/coordinate tools are
/// core and never removed by the profile.
#[must_use]
pub fn tool_requires_capability(name: &str) -> Option<CapabilityAction> {
    match normalize_tool_name(name) {
        "read" | "code_intel" | "skill" | "skill_lint" => Some(CapabilityAction::FsRead),
        "grep" | "glob" => Some(CapabilityAction::FsSearch),
        "write" | "edit" | "patch" | "symbol_edit" | "skill_write" => {
            Some(CapabilityAction::FsWrite)
        }
        "webfetch" | "websearch" => Some(CapabilityAction::Network),
        "subagent" => Some(CapabilityAction::Delegate),
        _ => None,
    }
}

/// Whether a tool should appear in the computed tool list for `profile`.
#[must_use]
pub fn tool_visible_with_profile(profile: &EffectiveCapabilityProfile, tool: &str) -> bool {
    let Some(action) = tool_requires_capability(tool) else {
        return true;
    };
    if profile.is_primary && is_core_action(action) {
        return true;
    }
    profile.holds_action(action)
}
