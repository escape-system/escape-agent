use escape_tools::ToolError;
use serde_json::{Value, json};

use crate::subagent::settings::{
    candidate_available_models, model_defaults_for_agent, model_value, normalize_model_ref,
};
use crate::subagent::spawn::QuotaSnapshot;
use crate::subagent::tree::optional_str;

use super::policy::enforce_coordinator_allowlist;
use super::quota::{collect_quota_denials, format_model_unavailable_error};
use super::types::{SelectModelParams, SelectedChildModel};

#[allow(clippy::too_many_lines)] // Sequential candidate/quota/credential resolution.
pub(in crate::subagent::spawn::prepare) async fn select_child_model(
    params: SelectModelParams<'_>,
) -> Result<SelectedChildModel, ToolError> {
    let SelectModelParams {
        runtime,
        agent,
        input,
        warm,
        caller_node,
        parent,
        parent_info,
        settings,
    } = params;
    let agent = escape_config::normalize_agent_id(agent);
    let parent_model = caller_node
        .model
        .clone()
        .or_else(|| parent.model.clone())
        .or_else(|| runtime.inner.config.config.model())
        .unwrap_or_default();
    let defaults = model_defaults_for_agent(&runtime.inner.config.config, settings, agent);
    let models = &settings.models;
    if let Some(error) = &models.error {
        // A half-read policy must never pick a child model: refuse before any
        // session row is written, naming the offending field.
        return Err(ToolError::new(format!("ModelsConfigError: {error}")));
    }
    let catalog = runtime.inner.config.catalog.current();
    let harness = runtime.harness_turn();
    let call_model = optional_str(input, "model")
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let tree_overrides =
        crate::subagent::model_control::load_tree_model_overrides(runtime, &caller_node.root_id)
            .await;
    let root_model =
        crate::subagent::model_control::root_session_model_ref(runtime, &caller_node.root_id).await;
    let tree_override_model = if call_model.is_none() {
        tree_overrides.for_agent(agent).map(str::to_owned)
    } else {
        None
    };

    if let Some(requested) = call_model.as_deref() {
        enforce_coordinator_allowlist(
            caller_node,
            agent,
            requested,
            models,
            &defaults,
            root_model.as_deref(),
            &tree_overrides,
        )?;
    }

    // Candidate resolution without model fallback:
    // - An explicit `model:` call argument is strict: only that single reference
    //   is evaluated, and any error/denial fails the spawn instead of falling back.
    // - Otherwise a session-tree override set via `subagent_model` takes precedence
    //   over static agent/default/parent settings.
    // - When neither is set, resolve the configured hierarchy (`Agent` ->
    //   `Default` -> `Parent`) without consulting `models.chain` or blocking
    //   on transient `model_health` cooldowns.
    let explicit_override = call_model.as_deref().or(tree_override_model.as_deref());
    let mut ordered: Vec<(String, escape_subagents::ModelSource)> = Vec::new();
    let push_ordered =
        |list: &mut Vec<(String, escape_subagents::ModelSource)>, reference: &str, source| {
            if reference.trim().is_empty() {
                return;
            }
            if list.iter().any(|(seen, _)| seen == reference) {
                return;
            }
            list.push((reference.to_owned(), source));
        };
    let organizer_chain: Vec<String> = if explicit_override.is_none()
        && agent == "organizer"
        && !defaults.agent_models.contains_key("organizer")
        && !defaults.policy_models.contains_key("organizer")
    {
        models
            .chains
            .get("organizer")
            .and_then(|chain| {
                chain
                    .iter()
                    .map(|s| s.trim())
                    .find(|s| !s.is_empty())
                    .map(str::to_owned)
            })
            .into_iter()
            .collect()
    } else {
        Vec::new()
    };

    if let Some(reference) = call_model.as_deref() {
        push_ordered(&mut ordered, reference, escape_subagents::ModelSource::Call);
    } else if let Some(reference) = tree_override_model.as_deref() {
        push_ordered(
            &mut ordered,
            reference,
            escape_subagents::ModelSource::Default,
        );
    } else {
        if let Some(reference) = defaults.agent_models.get(agent) {
            push_ordered(
                &mut ordered,
                reference,
                escape_subagents::ModelSource::Agent,
            );
        }
        if let Some(reference) = defaults.policy_models.get(agent) {
            push_ordered(
                &mut ordered,
                reference,
                escape_subagents::ModelSource::Agent,
            );
        }
        for reference in &organizer_chain {
            push_ordered(
                &mut ordered,
                reference,
                escape_subagents::ModelSource::Chain,
            );
        }
        if let Some(reference) = defaults.default_model.as_deref() {
            push_ordered(
                &mut ordered,
                reference,
                escape_subagents::ModelSource::Default,
            );
        }
        push_ordered(
            &mut ordered,
            &parent_model,
            escape_subagents::ModelSource::Parent,
        );
    }
    let source_of = |reference: &str| {
        let key = normalize_model_ref(reference);
        ordered
            .iter()
            .find(|(seen, _)| normalize_model_ref(seen) == key)
            .map_or(escape_subagents::ModelSource::Parent, |(_, source)| *source)
    };

    // Variant-insensitive de-duplication for the quota scan.
    let push_candidate = |list: &mut Vec<String>, reference: &str| {
        let trimmed = reference.trim();
        if trimmed.is_empty() {
            return;
        }
        let key = normalize_model_ref(trimmed);
        if list.iter().any(|seen| normalize_model_ref(seen) == key) {
            return;
        }
        list.push(trimmed.to_owned());
    };

    let mut candidates: Vec<String> = Vec::new();
    for (reference, _) in &ordered {
        push_candidate(&mut candidates, reference);
    }

    let ordered_refs: Vec<String> = ordered.iter().map(|(r, _)| r.clone()).collect();
    let available = candidate_available_models(
        &ordered_refs,
        &catalog,
        &runtime.inner.config.client,
        harness.as_deref(),
    );
    let (denied, quota_denials) =
        collect_quota_denials(&candidates, models, warm.quota_usage.as_deref(), agent);

    let filter = escape_subagents::model::CandidateFilter::new(&organizer_chain, &denied);
    let choice = if let Some(reference) = call_model.as_deref() {
        escape_subagents::model::resolve_model_with(
            Some(reference),
            None,
            escape_subagents::model::ModelDefaults::new(),
            "",
            &available,
            Some(&filter),
        )
    } else if let Some(reference) = tree_override_model.as_deref() {
        let mut override_defaults = escape_subagents::model::ModelDefaults::new();
        override_defaults.default_model = Some(reference.to_owned());
        escape_subagents::model::resolve_model_with(
            None,
            None,
            override_defaults,
            "",
            &available,
            Some(&filter),
        )
    } else {
        escape_subagents::model::resolve_model_with(
            None,
            Some(agent),
            defaults,
            &parent_model,
            &available,
            Some(&filter),
        )
    }
    .map_err(|error| format_model_unavailable_error(error, &quota_denials))?;

    // One typed skip list for both quota denials and resolver skips.
    let mut rejected_models: Vec<escape_subagents::ModelSkip> = Vec::new();
    for (reference, reason) in &quota_denials {
        rejected_models.push(escape_subagents::ModelSkip::new(
            reference.clone(),
            source_of(reference),
            escape_subagents::SkipReason::Denied,
        ));
        tracing::debug!(reference, reason, "models.quota denial");
    }
    for skip in &choice.skipped {
        if rejected_models
            .iter()
            .any(|seen| seen.reference == skip.reference)
        {
            continue;
        }
        rejected_models.push(skip.clone());
    }
    let credential_parent_info = if caller_node.model.is_some() {
        &warm.parent_info
    } else {
        parent_info
    };
    let mut model_value = model_value(
        &choice.reference,
        &catalog,
        &runtime.inner.config.client,
        harness.as_deref(),
    )?;
    let requested_key = optional_str(input, "key")
        .or_else(|| optional_str(input, "credentialID"))
        .or_else(|| tree_override_model.as_ref().and(tree_overrides.key.clone()));
    let chosen_provider = model_value
        .get("providerID")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let chosen_credential = runtime
        .resolve_spawn_credential(
            &chosen_provider,
            requested_key.as_deref(),
            credential_parent_info.model.as_ref(),
            choice.source == escape_subagents::ModelSource::Parent
                && caller_node.role != escape_subagents::Role::Coordinator,
        )
        .await
        .map_err(ToolError::new)?;
    if let Some(cid) = chosen_credential
        && let Some(obj) = model_value.as_object_mut()
    {
        obj.insert("credentialID".to_owned(), Value::String(cid));
    }
    let created_model: Option<escape_types::ModelRef> =
        serde_json::from_value(model_value.clone()).ok();
    // Key cooldowns for the chosen model's provider, so the caller can see that
    // the agents it spawns are working around an exhausted or revoked backup key
    // (`docs/27-key-pool.md`). Only the chosen provider is reported: a cooldown
    // on an unrelated provider says nothing about this child. Cooldowns are
    // process-local memory, so this is a snapshot, not a durable fact.
    let key_health: Vec<serde_json::Value> = match &created_model {
        Some(model) => {
            let now_ms = escape_types::now_millis();
            let provider = model.provider_id.trim().to_ascii_lowercase();
            let mut entries: Vec<Value> = runtime
                .key_pool()
                .entries(now_ms)
                .into_iter()
                .filter(|entry| entry.provider == provider)
                .map(|entry| {
                    let mut value = json!({
                        "untilMs": entry.until_ms,
                        "kind": entry.kind.as_str(),
                        "failures": entry.failures,
                    });
                    // The environment key has no credential row, so the field is
                    // omitted rather than reported as `null`.
                    if let Some(credential_id) = entry.credential_id {
                        value["credentialID"] = json!(credential_id);
                    }
                    value
                })
                .collect();
            if let Some(harness) = harness.as_deref() {
                for hp in harness.pool_health(now_ms) {
                    if hp.provider_id.trim().eq_ignore_ascii_case(&provider) {
                        for k in hp.keys {
                            if k.limited || k.cooldown_until_ms.is_some() {
                                let mut value = json!({
                                    "limited": k.limited,
                                    "failures": k.failures.unwrap_or(1),
                                });
                                if let Some(until) = k.cooldown_until_ms {
                                    value["untilMs"] = json!(until);
                                }
                                if let Some(kind) = k.kind {
                                    value["kind"] = json!(kind);
                                }
                                if let Some(credential_id) = k.credential_id {
                                    value["credentialID"] = json!(credential_id);
                                }
                                entries.push(value);
                            }
                        }
                    }
                }
            }
            entries
        }
        None => Vec::new(),
    };
    // Quota snapshot for the model that actually won, reusing `warm.quota_usage`
    // rather than scanning SQLite usage twice per spawn.
    let quota_snapshot = match (&models.quota, warm.quota_usage.as_deref()) {
        (Some(quota), Some(usage)) => {
            let provider_id = normalize_model_ref(&choice.reference)
                .split_once('/')
                .map_or_else(String::new, |(provider, _)| provider.to_owned());
            let evaluated = quota.evaluate(&choice.reference, usage);
            Some(QuotaSnapshot {
                provider_id,
                remaining_pct: evaluated.and_then(|s| s.remaining_percent),
                limited: evaluated.is_some_and(|s| s.limited),
                spend_usd: evaluated.and_then(|s| s.spend_usd),
                window_hours: quota.window_hours,
            })
        }
        _ => None,
    };
    Ok(SelectedChildModel {
        model_value,
        created_model,
        source: choice.source,
        quota_snapshot,
        key_health,
        rejected_models,
    })
}
