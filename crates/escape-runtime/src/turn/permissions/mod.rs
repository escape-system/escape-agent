mod actions;
mod authorize;
mod denial;
mod plan;
mod target;

#[cfg(test)]
mod tests;

pub use actions::tool_action;
pub(in crate::turn) use authorize::{authorize_tool_call, is_auto_allowed};
#[allow(unused_imports)]
pub(in crate::turn) use denial::{
    denied_by_complex_side_effect, emit_policy_denied, policy_failure_outcome, policy_tool_error,
    shell_guard_denial,
};
// Kept at the original module path even though callers only use them inside `permissions`.
#[allow(unused_imports)]
pub(in crate::turn) use plan::has_resource_scoped_allow;
#[allow(unused_imports)]
pub(in crate::turn) use target::{inside, permission_target};
