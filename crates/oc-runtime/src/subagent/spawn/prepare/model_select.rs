use oc_tools::ToolError;
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::super::QuotaSnapshot;
use crate::subagent::settings::{
    SubagentSettings, candidate_available_models, model_defaults_for_agent, model_value,
    normalize_model_ref,
};
use crate::subagent::state::WarmCallerData;
use crate::subagent::tree::optional_str;

pub(super) struct SelectedChildModel {
    pub model_value: Value,
    pub created_model: Option<oc_types::ModelRef>,
    pub source: oc_subagents::ModelSource,
    pub quota_snapshot: Option<QuotaSnapshot>,
    pub key_health: Vec<Value>,
    pub rejected_models: Vec<oc_subagents::ModelSkip>,
}

pub(super) struct SelectModelParams<'a> {
    pub runtime: &'a Runtime,
    pub agent: &'a str,
    pub input: &'a Value,
    pub warm: &'a WarmCallerData,
    pub caller_node: &'a oc_subagents::SessionNode,
    pub parent: &'a oc_subagents::SessionNode,
    pub parent_info: &'a oc_types::SessionInfo,
    pub settings: &'a SubagentSettings,
}

fn enforce_coordinator_allowlist(
    caller_node: &oc_subagents::SessionNode,
    agent: &str,
    requested: &str,
    models: &crate::subagent::settings::ModelsPolicy,
    defaults: &oc_subagents::model::ModelDefaults,
) -> Result<(), ToolError> {
    if caller_node.role == oc_subagents::Role::Coordinator
        && let Some(allowed) = models.coordinator_allowlist_for(agent, defaults)
    {
        let requested_norm = crate::subagent::settings::normalize_model_ref(requested);
        let permitted = allowed.iter().any(|candidate| {
            crate::subagent::settings::normalize_model_ref(candidate) == requested_norm
        });
        if !permitted {
            return Err(ToolError::new(format!(
                "ModelPolicyError: coordinator cannot select unlisted model `{requested}` for `{agent}`; choose from the curated list: {}",
                allowed.join(", ")
            )));
        }
    }
    Ok(())
}

fn find_usage_row<'a>(
    usage: &'a [oc_store::ModelUsageRow],
    reference: &str,
) -> Option<&'a oc_store::ModelUsageRow> {
    let target = normalize_model_ref(reference);
    usage
        .iter()
        .find(|row| target == normalize_model_ref(&format!("{}/{}", row.provider_id, row.model_id)))
}

fn collect_quota_denials(
    candidates: &[String],
    models: &crate::subagent::settings::ModelsPolicy,
    quota_usage: Option<&[oc_store::ModelUsageRow]>,
    agent: &str,
) -> (Vec<String>, Vec<(String, String)>) {
    let mut denied: Vec<String> = Vec::new();
    let mut quota_denials: Vec<(String, String)> = Vec::new();
    if let (Some(quota), Some(usage)) = (&models.quota, quota_usage) {
        let fraction = quota.usable_fraction();
        // `(100 - reserve_percent)` as an integer so request counts never go
        // through a lossy float.
        let paid_percent = 100_u128.saturating_sub(u128::from(quota.reserve_percent));
        for reference in candidates {
            let Some(budget) = quota.budget_for(reference) else {
                continue;
            };
            let row = find_usage_row(usage, reference);
            let cost = row.map_or(0.0, |row| row.cost);
            let requests = u64::try_from(row.map_or(0, |row| row.requests)).unwrap_or(0);
            let cost_cap = budget.max_cost_usd.map(|max| max * fraction);
            let over_cost = cost_cap.is_some_and(|cap| cost >= cap);
            let over_requests = budget
                .max_requests
                .is_some_and(|max| u128::from(requests) * 100 >= u128::from(max) * paid_percent);
            if over_cost || over_requests {
                let reason = if over_cost {
                    format!("quota_cost {cost:.2}/{:.2}", cost_cap.unwrap_or_default())
                } else {
                    format!(
                        "quota_requests {requests}/{}",
                        budget.max_requests.unwrap_or_default()
                    )
                };
                denied.push(reference.clone());
                quota_denials.push((reference.clone(), reason));
            }
        }
        if !quota_denials.is_empty() {
            tracing::debug!(
                ?quota_denials,
                agent,
                "models.quota denied spawn candidates"
            );
        }
    }
    (denied, quota_denials)
}

fn format_model_unavailable_error(
    error: impl std::fmt::Display,
    quota_denials: &[(String, String)],
) -> ToolError {
    let denials = quota_denials
        .iter()
        .map(|(model, reason)| format!("{model} ({reason})"))
        .collect::<Vec<_>>()
        .join(", ");
    if denials.is_empty() {
        ToolError::new(format!("ModelUnavailableError: {error}"))
    } else {
        ToolError::new(format!(
            "ModelUnavailableError: {error}; quota-denied: {denials}"
        ))
    }
}

/// Resolve an explicit `model` and/or `key` override when continuing an existing worker session.
pub(in crate::subagent::spawn) async fn resolve_continuation_model(
    runtime: &Runtime,
    warm: &WarmCallerData,
    caller_node: &oc_subagents::SessionNode,
    target_info: &oc_types::SessionInfo,
    effective_agent: &str,
    input: &Value,
) -> Result<Option<Value>, ToolError> {
    let effective_agent = oc_config::normalize_agent_id(effective_agent);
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
        let filter = oc_subagents::model::CandidateFilter::new(&[], &denied);
        let choice = oc_subagents::model::resolve_model_with(
            Some(requested),
            None,
            oc_subagents::model::ModelDefaults::new(),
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

#[allow(clippy::too_many_lines)] // Sequential candidate/quota/credential resolution.
pub(super) async fn select_child_model(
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
    let agent = oc_config::normalize_agent_id(agent);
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

    if let Some(requested) = call_model.as_deref() {
        enforce_coordinator_allowlist(caller_node, agent, requested, models, &defaults)?;
    }

    // Candidate resolution without model fallback:
    // - An explicit `model:` call argument is strict: only that single reference
    //   is evaluated, and any error/denial fails the spawn instead of falling back.
    // - When `model` is omitted, resolve the configured hierarchy (`Agent` ->
    //   `Default` -> `Parent`) without consulting `models.chain` or blocking
    //   on transient `model_health` cooldowns.
    let mut ordered: Vec<(String, oc_subagents::ModelSource)> = Vec::new();
    let push_ordered =
        |list: &mut Vec<(String, oc_subagents::ModelSource)>, reference: &str, source| {
            if reference.trim().is_empty() {
                return;
            }
            if list.iter().any(|(seen, _)| seen == reference) {
                return;
            }
            list.push((reference.to_owned(), source));
        };
    let organizer_chain: Vec<String> = if call_model.is_none()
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
        push_ordered(&mut ordered, reference, oc_subagents::ModelSource::Call);
    } else {
        if let Some(reference) = defaults.agent_models.get(agent) {
            push_ordered(&mut ordered, reference, oc_subagents::ModelSource::Agent);
        }
        if let Some(reference) = defaults.policy_models.get(agent) {
            push_ordered(&mut ordered, reference, oc_subagents::ModelSource::Agent);
        }
        for reference in &organizer_chain {
            push_ordered(&mut ordered, reference, oc_subagents::ModelSource::Chain);
        }
        if let Some(reference) = defaults.default_model.as_deref() {
            push_ordered(&mut ordered, reference, oc_subagents::ModelSource::Default);
        }
        push_ordered(
            &mut ordered,
            &parent_model,
            oc_subagents::ModelSource::Parent,
        );
    }
    let source_of = |reference: &str| {
        let key = normalize_model_ref(reference);
        ordered
            .iter()
            .find(|(seen, _)| normalize_model_ref(seen) == key)
            .map_or(oc_subagents::ModelSource::Parent, |(_, source)| *source)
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

    let filter = oc_subagents::model::CandidateFilter::new(&organizer_chain, &denied);
    let choice = if let Some(reference) = call_model.as_deref() {
        oc_subagents::model::resolve_model_with(
            Some(reference),
            None,
            oc_subagents::model::ModelDefaults::new(),
            "",
            &available,
            Some(&filter),
        )
    } else {
        oc_subagents::model::resolve_model_with(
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
    let mut rejected_models: Vec<oc_subagents::ModelSkip> = Vec::new();
    for (reference, reason) in &quota_denials {
        rejected_models.push(oc_subagents::ModelSkip::new(
            reference.clone(),
            source_of(reference),
            oc_subagents::SkipReason::Denied,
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
    let requested_key = optional_str(input, "key").or_else(|| optional_str(input, "credentialID"));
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
            choice.source == oc_subagents::ModelSource::Parent
                && caller_node.role != oc_subagents::Role::Coordinator,
        )
        .await
        .map_err(ToolError::new)?;
    if let Some(cid) = chosen_credential
        && let Some(obj) = model_value.as_object_mut()
    {
        obj.insert("credentialID".to_owned(), Value::String(cid));
    }
    let created_model: Option<oc_types::ModelRef> =
        serde_json::from_value(model_value.clone()).ok();
    // Key cooldowns for the chosen model's provider, so the caller can see that
    // the agents it spawns are working around an exhausted or revoked backup key
    // (`docs/27-key-pool.md`). Only the chosen provider is reported: a cooldown
    // on an unrelated provider says nothing about this child. Cooldowns are
    // process-local memory, so this is a snapshot, not a durable fact.
    let key_health: Vec<serde_json::Value> = match &created_model {
        Some(model) => {
            let now_ms = oc_types::now_millis();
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
            let row = find_usage_row(usage, &choice.reference);
            let spend = row.map(|row| row.cost);
            let requests = u64::try_from(row.map_or(0, |row| row.requests)).unwrap_or(0);
            let paid_percent = 100_u128.saturating_sub(u128::from(quota.reserve_percent));
            let budget = quota.budget_for(&choice.reference);
            let remaining_pct = budget.and_then(|budget| {
                let max = budget.max_cost_usd?;
                if max <= 0.0 {
                    return Some(0.0);
                }
                Some((((max - spend.unwrap_or(0.0)) / max) * 100.0).clamp(0.0, 100.0))
            });
            let over_requests = budget.is_some_and(|budget| {
                budget
                    .max_requests
                    .is_some_and(|max| u128::from(requests) * 100 >= u128::from(max) * paid_percent)
            });
            Some(super::super::QuotaSnapshot {
                provider_id,
                remaining_pct,
                limited: remaining_pct.is_some_and(|pct| pct <= 0.0) || over_requests,
                spend_usd: spend,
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
