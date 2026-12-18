use serde_json::Value;

use super::super::budget;

pub(super) fn is_coordinated_worker(info: &escape_types::SessionInfo) -> bool {
    info.metadata
        .as_ref()
        .and_then(|meta| meta.get("coordinatorID"))
        .and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty())
}

pub(super) fn can_run_tool_step_next(
    step_number: usize,
    cap: usize,
    grants: &[usize],
    initial_cap: usize,
    policy: &budget::BudgetPolicy,
) -> bool {
    let next_step = step_number.saturating_add(1);
    if next_step < cap {
        return true;
    }
    next_step > 0
        && cap >= policy.min_cap
        && budget::can_extend_with_policy(grants, initial_cap, cap, policy)
}

pub(super) fn is_instruction_mutating_tool(name: &str) -> bool {
    matches!(
        name,
        "box_write"
            | "box_edit"
            | "box_meta"
            | "box_delete"
            | "goal_set"
            | "goal_update"
            | "goal_complete"
    )
}
