use escape_tools::ToolError;

use crate::subagent::model_control::SubagentModelOverrides;

pub(super) fn enforce_coordinator_allowlist(
    caller_node: &escape_subagents::SessionNode,
    agent: &str,
    requested: &str,
    models: &crate::subagent::settings::ModelsPolicy,
    defaults: &escape_subagents::model::ModelDefaults,
    root_model: Option<&str>,
    tree_overrides: &SubagentModelOverrides,
) -> Result<(), ToolError> {
    if caller_node.role == escape_subagents::Role::Coordinator
        && let Some(allowed) = models.coordinator_allowlist_for(agent, defaults)
    {
        let requested_norm = crate::subagent::settings::normalize_model_ref(requested);
        let permitted = allowed.iter().any(|candidate| {
            crate::subagent::settings::normalize_model_ref(candidate) == requested_norm
        }) || root_model.is_some_and(|root| {
            crate::subagent::settings::normalize_model_ref(root) == requested_norm
        }) || tree_overrides.allows_reference(requested);
        if !permitted {
            return Err(ToolError::new(format!(
                "ModelPolicyError: coordinator cannot select unlisted model `{requested}` for `{agent}`; choose from the curated list: {}",
                allowed.join(", ")
            )));
        }
    }
    Ok(())
}
