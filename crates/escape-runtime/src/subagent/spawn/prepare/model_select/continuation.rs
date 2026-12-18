use escape_tools::ToolError;
use serde_json::Value;

use crate::runtime::Runtime;
use crate::subagent::settings::{
    candidate_available_models, model_defaults_for_agent, model_value,
};
use crate::subagent::state::WarmCallerData;
use crate::subagent::tree::optional_str;

use super::policy::enforce_coordinator_allowlist;
use super::quota::{collect_quota_denials, format_model_unavailable_error};

/// Resolve an explicit `model` and/or `key` override when continuing an existing worker session.
pub(in crate::subagent::spawn) async fn resolve_continuation_model(
    runtime: &Runtime,
    warm: &WarmCallerData,
    caller_node: &escape_subagents::SessionNode,
    target_info: &escape_types::SessionInfo,
    effective_agent: &str,
    input: &Value,
) -> Result<Option<Value>, ToolError> {
    let effective_agent = escape_config::normalize_agent_id(effective_agent);
    let call_model = optional_str(input, "model")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let requested_key = optional_str(input, "key").or_else(|| optional_str(input, "credentialID"));
    if call_model.is_none() && requested_key.is_none() {
        return Ok(None);
    }

    let settings = &warm.settings;
    let models = &settings.models;
    if let Some(error) = &models.error {
        return Err(ToolError::new(format!("ModelsConfigError: {error}")));
    }

    if let Some(requested) = call_model.as_deref() {
        let defaults =
            model_defaults_for_agent(&runtime.inner.config.config, settings, effective_agent);
        enforce_coordinator_allowlist(caller_node, effective_agent, requested, models, &defaults)?;
        let catalog = runtime.inner.config.catalog.current();
        let harness = runtime.harness_turn();
        let candidates = vec![requested.to_owned()];
        let available = candidate_available_models(
            &candidates,
            &catalog,
            &runtime.inner.config.client,
            harness.as_deref(),
        );
        let (denied, quota_denials) = collect_quota_denials(
            &candidates,
            models,
            warm.quota_usage.as_deref(),
            effective_agent,
        );
        let filter = escape_subagents::model::CandidateFilter::new(&[], &denied);
        let choice = escape_subagents::model::resolve_model_with(
            Some(requested),
            None,
            escape_subagents::model::ModelDefaults::new(),
            "",
            &available,
            Some(&filter),
        )
        .map_err(|error| format_model_unavailable_error(error, &quota_denials))?;
        let mut mv = model_value(
            &choice.reference,
            &catalog,
            &runtime.inner.config.client,
            harness.as_deref(),
        )?;
        let chosen_provider = mv
            .get("providerID")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let same_provider = target_info
            .model
            .as_ref()
            .is_some_and(|existing| existing.provider_id == chosen_provider);
        let chosen_credential = runtime
            .resolve_spawn_credential(
                &chosen_provider,
                requested_key.as_deref(),
                target_info.model.as_ref().filter(|_| same_provider),
                same_provider,
            )
            .await
            .map_err(ToolError::new)?;
        if let Some(cid) = chosen_credential
            && let Some(obj) = mv.as_object_mut()
        {
            obj.insert("credentialID".to_owned(), Value::String(cid));
        }
        return Ok(Some(mv));
    }

    let Some(existing) = target_info.model.as_ref() else {
        return Err(ToolError::new(
            "ModelUnavailableError: session has no configured model for key rotation; pass `model` explicitly",
        ));
    };
    let mut mv = serde_json::to_value(existing)
        .map_err(|error| ToolError::new(format!("InvalidModelState: {error}")))?;
    let chosen_credential = runtime
        .resolve_spawn_credential(
            &existing.provider_id,
            requested_key.as_deref(),
            Some(existing),
            false,
        )
        .await
        .map_err(ToolError::new)?;
    if let Some(cid) = chosen_credential
        && let Some(obj) = mv.as_object_mut()
    {
        obj.insert("credentialID".to_owned(), Value::String(cid));
    }
    Ok(Some(mv))
}
