use std::time::Duration;

use oc_store::{NewSession, NewSessionTree};
use oc_subagents::{BudgetError, Policy, SpawnError};
use oc_tools::{ToolContext, ToolError};
use oc_types::SessionId;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;

use super::super::settings::{
    available_agents, available_models, model_defaults, model_key, model_value, requested_role,
};
use super::super::tree::{
    budget_error, load_info, load_node, optional_str, runtime_error, spawn_error, store_error,
};
use super::super::wait::enqueue_prompt;
use super::{PartitionMeta, SpawnContext, SpawnedPartitionChild};

pub(super) fn parse_optional_usize(input: &Value, key: &str) -> Result<Option<usize>, ToolError> {
    let Some(val) = input.get(key) else {
        return Ok(None);
    };
    if val.is_null() {
        return Ok(None);
    }
    let Some(n) = val.as_u64() else {
        return Err(ToolError::new(format!(
            "{key} must be a non-negative integer"
        )));
    };
    usize::try_from(n)
        .map(Some)
        .map_err(|_| ToolError::new(format!("{key} is too large")))
}

pub(super) async fn resolve_manual_partition(
    ctx: &ToolContext,
    prompt: &str,
    partition_index: Option<usize>,
    partition_count: Option<usize>,
) -> Result<Option<(String, PartitionMeta)>, ToolError> {
    match (partition_index, partition_count) {
        (None, None) => Ok(None),
        (Some(_), None) | (None, Some(_)) => Err(ToolError::new(
            "partition_index and partition_count must both be provided together",
        )),
        (Some(idx), Some(count)) => {
            if !(2..=16).contains(&count) {
                return Err(ToolError::new("partition_count must be between 2 and 16"));
            }
            if idx >= count {
                return Err(ToolError::new(format!(
                    "partition_index ({idx}) must be less than partition_count ({count})"
                )));
            }
            let partitioned =
                oc_tools::code_map::partition_task(ctx, &ctx.directory, prompt, count, 2000)
                    .await?;
            let section = partitioned.prompt_section_for(idx).unwrap_or_default();
            let files = partitioned
                .slices
                .iter()
                .find(|s| s.index == idx)
                .map(|s| s.files.clone())
                .unwrap_or_default();
            Ok(Some((
                section,
                PartitionMeta {
                    index: idx,
                    count: partitioned.slices.len().max(1),
                    files,
                },
            )))
        }
    }
}

async fn compute_warm_caller(
    runtime: &Runtime,
    caller: &str,
) -> Result<crate::subagent::state::WarmCallerData, ToolError> {
    let parent = load_node(runtime, caller).await?;
    let parent_info = load_info(runtime, caller).await?;
    let settings = crate::subagent::settings::settings_for_session(runtime, caller).await;
    let available = available_agents(&runtime.inner.config.config);
    let primary_only = crate::subagent::settings::primary_only_agents(&runtime.inner.config.config);
    let quota_usage = match &settings.models.quota {
        Some(quota) => {
            let window_ms = i64::from(quota.window_hours) * 3_600_000;
            let usage = runtime
                .inner
                .config
                .store
                .model_usage(oc_types::now_millis().saturating_sub(window_ms))
                .await
                .map_err(|error| store_error(&error))?;
            Some(usage)
        }
        None => None,
    };
    Ok(crate::subagent::state::WarmCallerData {
        parent,
        parent_info,
        settings,
        available_agents: available,
        primary_only,
        quota_usage,
    })
}

impl Runtime {
    /// Start pre-loading subagent caller metadata while tool-call JSON arguments stream.
    pub(crate) fn prewarm_subagent_caller(&self, caller: &str) {
        let now = oc_types::now_millis();
        let cell = {
            let mut state = self.inner.subagents.lock().expect("subagent state");
            if let Some(existing) = state.warm_callers.get(caller)
                && now.saturating_sub(existing.created_ms) < crate::subagent::state::PREWARM_TTL_MS
            {
                return;
            }
            let cell = std::sync::Arc::new(tokio::sync::OnceCell::new());
            state.warm_callers.insert(
                caller.to_owned(),
                crate::subagent::state::WarmCallerSlot {
                    created_ms: now,
                    cell: std::sync::Arc::clone(&cell),
                },
            );
            cell
        };
        let runtime = self.clone();
        let caller = caller.to_owned();
        tokio::spawn(async move {
            let _ = cell
                .get_or_try_init(|| async {
                    compute_warm_caller(&runtime, &caller)
                        .await
                        .map(std::sync::Arc::new)
                })
                .await;
        });
    }

    /// Clear any step-scoped subagent caller pre-warm state once tool dispatch finishes.
    pub(crate) fn clear_subagent_prewarm(&self, caller: &str) {
        self.inner
            .subagents
            .lock()
            .expect("subagent state")
            .warm_callers
            .remove(caller);
    }

    pub(super) async fn load_warm_caller(
        &self,
        caller: &str,
    ) -> Result<std::sync::Arc<crate::subagent::state::WarmCallerData>, ToolError> {
        let now = oc_types::now_millis();
        let slot = {
            let state = self.inner.subagents.lock().expect("subagent state");
            state
                .warm_callers
                .get(caller)
                .filter(|entry| {
                    now.saturating_sub(entry.created_ms) < crate::subagent::state::PREWARM_TTL_MS
                })
                .map(|entry| std::sync::Arc::clone(&entry.cell))
        };
        if let Some(cell) = slot {
            return cell
                .get_or_try_init(|| async {
                    compute_warm_caller(self, caller)
                        .await
                        .map(std::sync::Arc::new)
                })
                .await
                .map(std::sync::Arc::clone);
        }
        compute_warm_caller(self, caller)
            .await
            .map(std::sync::Arc::new)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SpawnPlacement {
    Child,
    Parent,
    Peer,
}

// Long because the spawn decision has to report every refusal (limits, model,
// quota) before any session row exists; splitting it would hide that ordering.
#[allow(clippy::too_many_lines)]
pub(super) async fn prepare_spawn_context(
    runtime: &Runtime,
    caller: &str,
    agent: &str,
    input: &Value,
    warm: &crate::subagent::state::WarmCallerData,
) -> Result<SpawnContext, ToolError> {
    let settings = &warm.settings;
    let caller_node = &warm.parent;
    let role = requested_role(input, settings, agent);
    let mut limits = settings.limits.clone();
    if !limits.enabled {
        return Err(spawn_error(&SpawnError::Disabled));
    }
    if !caller_node.spawn_allowed {
        return Err(spawn_error(&SpawnError::SpawnNotAllowed {
            id: caller.to_owned(),
        }));
    }
    if let Some(over) = settings.overrides.get(&caller_node.agent)
        && over.allow_spawn == Some(false)
    {
        return Err(spawn_error(&SpawnError::SpawnNotAllowed {
            id: caller.to_owned(),
        }));
    }

    let placement = match input.pointer("/spawn/attach") {
        None | Some(Value::Null) => {
            if caller_node.role == oc_subagents::Role::Coordinator
                && caller_node.parent_id.is_some()
                && role != oc_subagents::Role::Coordinator
            {
                SpawnPlacement::Parent
            } else if role == oc_subagents::Role::Coordinator
                && caller_node.role != oc_subagents::Role::Coordinator
            {
                SpawnPlacement::Peer
            } else {
                SpawnPlacement::Child
            }
        }
        Some(Value::String(val)) => match val.trim() {
            "parent" => {
                if caller_node.role != oc_subagents::Role::Coordinator {
                    return Err(ToolError::new(
                        "SpawnForbiddenError: only coordinator sessions may attach workers to their parent session",
                    ));
                }
                if caller_node.parent_id.is_none() {
                    return Err(ToolError::new(
                        "SpawnForbiddenError: root session has no parent session to attach to",
                    ));
                }
                SpawnPlacement::Parent
            }
            "peer" => {
                if role != oc_subagents::Role::Coordinator {
                    return Err(ToolError::new(
                        "SpawnForbiddenError: only coordinator sessions may attach as peers",
                    ));
                }
                SpawnPlacement::Peer
            }
            "child" => SpawnPlacement::Child,
            other => {
                return Err(ToolError::new(format!(
                    "InvalidToolInput: spawn.attach must be \"peer\", \"parent\", or \"child\", got {other:?}"
                )));
            }
        },
        Some(_) => {
            return Err(ToolError::new(
                "InvalidToolInput: spawn.attach must be a string (\"peer\", \"parent\", or \"child\")",
            ));
        }
    };

    let (parent_id, peer_id, coordinator_id, mut parent, parent_info) = match placement {
        SpawnPlacement::Parent => {
            let upper_id = caller_node
                .parent_id
                .clone()
                .expect("coordinator logical parent checked above");
            let upper_node = load_node(runtime, &upper_id).await?;
            let upper_info = load_info(runtime, &upper_id).await?;
            (
                Some(upper_id),
                None,
                Some(caller.to_owned()),
                upper_node,
                upper_info,
            )
        }
        SpawnPlacement::Peer => {
            let physical_parent = warm
                .parent_info
                .parent_id
                .as_ref()
                .map(|id| id.as_str().to_owned());
            let (target_node, target_info) = if let Some(upper_id) = physical_parent.as_deref() {
                (
                    load_node(runtime, upper_id).await?,
                    load_info(runtime, upper_id).await?,
                )
            } else {
                (caller_node.clone(), warm.parent_info.clone())
            };
            (
                physical_parent,
                Some(caller.to_owned()),
                None,
                target_node,
                target_info,
            )
        }
        SpawnPlacement::Child => (
            Some(caller.to_owned()),
            None,
            None,
            caller_node.clone(),
            warm.parent_info.clone(),
        ),
    };

    if let Some(over) = settings.overrides.get(&parent.agent)
        && let Some(max_children) = over.max_children
    {
        limits.max_children = max_children;
    }
    let cap_target = parent_id.as_deref().unwrap_or(caller);
    let active = runtime
        .inner
        .config
        .store
        .active_child_count(cap_target)
        .await
        .unwrap_or(parent.child_count);
    if active < parent.child_count {
        parent.child_count = active;
    }
    let available = &warm.available_agents;
    let primary_only = &warm.primary_only;
    let requested_depth = input
        .get("spawn")
        .and_then(|spawn| spawn.get("max_depth"))
        .and_then(Value::as_u64)
        .map(|depth| u32::try_from(depth).unwrap_or(u32::MAX));
    let mut plan = if placement == SpawnPlacement::Peer {
        let mut caller_limits = settings.limits.clone();
        if let Some(over) = settings.overrides.get(&caller_node.agent)
            && let Some(max_children) = over.max_children
        {
            caller_limits.max_children = max_children;
        }
        let mut caller_policy_node = caller_node.clone();
        let caller_active = runtime
            .inner
            .config
            .store
            .active_child_count(caller)
            .await
            .unwrap_or(caller_policy_node.child_count);
        if caller_active < caller_policy_node.child_count {
            caller_policy_node.child_count = caller_active;
        }
        let mut peer_plan = Policy::new(caller_limits)
            .spawn_with_primary(
                &caller_policy_node,
                agent,
                requested_depth,
                available,
                primary_only,
            )
            .map_err(|error| spawn_error(&error))?;
        if parent.id != caller && parent.child_count >= limits.max_children {
            return Err(spawn_error(&SpawnError::ChildLimit {
                id: parent.id.clone(),
                children: parent.child_count,
                max: limits.max_children,
            }));
        }
        peer_plan.depth = caller_node.depth;
        // A peer coordinator runs beside the caller at the caller's depth and
        // delegates work onto the caller's session, so it keeps the caller's
        // spawn permission even when `subagents.allow_spawn` disables deeper
        // worker-to-worker nesting.
        peer_plan.spawn_allowed = caller_node.spawn_allowed;
        peer_plan
    } else {
        Policy::new(limits.clone())
            .spawn_with_primary(&parent, agent, requested_depth, available, primary_only)
            .map_err(|error| spawn_error(&error))?
    };

    if !caller_node.spawn_allowed {
        plan.spawn_allowed = false;
    }
    if let Some(over) = settings.overrides.get(agent)
        && over.allow_spawn == Some(false)
    {
        plan.spawn_allowed = false;
    }
    if input
        .get("spawn")
        .and_then(|spawn| spawn.get("allow"))
        .and_then(Value::as_bool)
        == Some(false)
    {
        plan.spawn_allowed = false;
    }

    let parent_model = caller_node
        .model
        .clone()
        .or_else(|| parent.model.clone())
        .or_else(|| runtime.inner.config.config.model())
        .unwrap_or_default();
    let defaults = model_defaults(&runtime.inner.config.config, settings);
    let models = &settings.models;
    if let Some(error) = &models.error {
        // A half-read policy must never pick a child model: refuse before any
        // session row is written, naming the offending field.
        return Err(ToolError::new(format!("ModelsConfigError: {error}")));
    }
    let available = available_models(
        &runtime.inner.config.catalog.current(),
        &runtime.inner.config.client,
    );
    let call_model = optional_str(input, "model");

    if caller_node.role == oc_subagents::Role::Coordinator
        && let Some(requested) = call_model.as_deref()
        && let Some(allowed) = models.coordinator_allowlist_for(agent, &defaults)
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
        let key = crate::subagent::settings::model_key(reference);
        ordered
            .iter()
            .find(|(seen, _)| crate::subagent::settings::model_key(seen) == key)
            .map_or(oc_subagents::ModelSource::Parent, |(_, source)| *source)
    };

    // Variant-insensitive de-duplication for the quota scan.
    let push_candidate = |list: &mut Vec<String>, reference: &str| {
        if reference.trim().is_empty() {
            return;
        }
        let key = model_key(reference);
        if list.iter().any(|seen| model_key(seen) == key) {
            return;
        }
        list.push(reference.to_owned());
    };

    let mut candidates: Vec<String> = Vec::new();
    for (reference, _) in &ordered {
        push_candidate(&mut candidates, reference);
    }

    let mut denied: Vec<String> = Vec::new();
    let mut quota_denials: Vec<(String, String)> = Vec::new();
    if let (Some(quota), Some(usage)) = (&models.quota, warm.quota_usage.as_deref()) {
        let fraction = quota.usable_fraction();
        // `(100 - reserve_percent)` as an integer so request counts never go
        // through a lossy float.
        let paid_percent = 100_u128.saturating_sub(u128::from(quota.reserve_percent));
        for reference in &candidates {
            let Some(budget) = quota.budget_for(reference) else {
                continue;
            };
            let key = crate::subagent::settings::model_key(reference);
            let normalize = |value: &str| value.to_ascii_lowercase().replace('.', "-");
            let row = usage.iter().find(|row| {
                normalize(&key) == normalize(&format!("{}/{}", row.provider_id, row.model_id))
            });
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
    .map_err(|error| {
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
    })?;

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
        &parent_info
    };
    let mut model_value = model_value(
        &choice.reference,
        &runtime.inner.config.catalog.current(),
        &runtime.inner.config.client,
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
            choice.source == oc_subagents::ModelSource::Parent,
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
            let provider = model.provider_id.trim().to_ascii_lowercase();
            runtime
                .key_pool()
                .entries(oc_types::now_millis())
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
                .collect()
        }
        None => Vec::new(),
    };
    // Quota snapshot for the model that actually won, reusing `warm.quota_usage`
    // rather than scanning SQLite usage twice per spawn.
    let quota_snapshot = match (&models.quota, warm.quota_usage.as_deref()) {
        (Some(quota), Some(usage)) => {
            let key = crate::subagent::settings::model_key(&choice.reference);
            let provider_id = key
                .split_once('/')
                .map_or_else(String::new, |(provider, _)| provider.to_owned());
            let normalize = |value: &str| value.to_ascii_lowercase().replace('.', "-");
            let row = usage.iter().find(|row| {
                normalize(&key) == normalize(&format!("{}/{}", row.provider_id, row.model_id))
            });
            let spend = row.map(|row| row.cost);
            let remaining_pct = quota.budget_for(&choice.reference).and_then(|budget| {
                let max = budget.max_cost_usd?;
                if max <= 0.0 {
                    return Some(0.0);
                }
                Some((((max - spend.unwrap_or(0.0)) / max) * 100.0).clamp(0.0, 100.0))
            });
            Some(super::QuotaSnapshot {
                provider_id,
                remaining_pct,
                limited: remaining_pct.is_some_and(|pct| pct <= 0.0),
                spend_usd: spend,
                window_hours: quota.window_hours,
            })
        }
        _ => None,
    };
    let lane = optional_str(input, "lane");
    let group = optional_str(input, "group").and_then(|g| {
        let trimmed = g.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    });

    Ok(SpawnContext {
        runtime: runtime.clone(),
        caller: caller.to_owned(),
        parent_id,
        peer_id,
        coordinator_id,
        agent: agent.to_owned(),
        settings: settings.clone(),
        limits,
        active_children: parent.child_count,
        plan,
        parent_root_id: parent.root_id,
        parent_info,
        model_value,
        created_model,
        model_source: choice.source,
        quota_snapshot,
        key_health,
        rejected_models,
        role,
        lane,
        group,
    })
}

pub(super) async fn reserve_spawn_slots(
    runtime: &Runtime,
    caller: &str,
    limits: &oc_subagents::Limits,
    active_children: u32,
    count: u32,
    cancel: Option<&CancellationToken>,
) -> Result<(), ToolError> {
    loop {
        let result = {
            let mut state = runtime.inner.subagents.lock().expect("subagent state");
            state
                .spawn_budget(caller, limits, active_children)
                .try_spawn_batch(count, oc_types::now_millis())
        };
        match result {
            Ok(()) => return Ok(()),
            Err(
                ref error @ BudgetError::RateLimited {
                    retry_after_ms,
                    max_per_minute,
                    ..
                },
            ) if max_per_minute >= count && retry_after_ms > 0 && retry_after_ms <= 25_000 => {
                let wait_ms = u64::try_from(retry_after_ms.saturating_add(25)).unwrap_or(25);
                let wait = Duration::from_millis(wait_ms);
                if let Some(cancel) = cancel {
                    tokio::select! {
                        () = cancel.cancelled() => return Err(budget_error(error)),
                        () = tokio::time::sleep(wait) => {}
                    }
                } else {
                    tokio::time::sleep(wait).await;
                }
            }
            Err(error) => return Err(budget_error(&error)),
        }
    }
}

pub(super) async fn create_and_notify_child(
    ctx_spawn: &SpawnContext,
    description: &str,
    prompt: &str,
    partition: Option<&PartitionMeta>,
) -> Result<SpawnedPartitionChild, ToolError> {
    let runtime = &ctx_spawn.runtime;
    let child = SessionId::new().into_inner();
    let mut meta = serde_json::Map::new();
    if let Some(coord) = &ctx_spawn.coordinator_id {
        meta.insert("coordinatorID".to_owned(), Value::String(coord.clone()));
    }
    if let Some(peer) = &ctx_spawn.peer_id {
        meta.insert("peerID".to_owned(), Value::String(peer.clone()));
    }
    if let Some(lane) = &ctx_spawn.lane {
        meta.insert("lane".to_owned(), Value::String(lane.clone()));
    }
    if let Some(group) = &ctx_spawn.group {
        meta.insert("group".to_owned(), Value::String(group.clone()));
    }
    if let Some(part) = partition {
        meta.insert("partition_index".to_owned(), json!(part.index));
        meta.insert("partition_count".to_owned(), json!(part.count));
        meta.insert("partition_files".to_owned(), json!(part.files));
    }
    let metadata = if meta.is_empty() {
        None
    } else {
        Some(Value::Object(meta))
    };
    let created_metadata = metadata.as_ref().and_then(Value::as_object).cloned();

    runtime
        .inner
        .config
        .store
        .create_session_with_tree(
            NewSession {
                id: child.clone(),
                parent_id: ctx_spawn.parent_id.clone(),
                project_id: ctx_spawn.parent_info.project_id.to_string(),
                directory: ctx_spawn.parent_info.location.directory.clone(),
                title: Some(description.to_owned()),
                agent: Some(ctx_spawn.agent.clone()),
                model: Some(ctx_spawn.model_value.clone()),
                metadata,
                permissions: None,
                time_created: oc_types::now_millis(),
            },
            NewSessionTree {
                root_id: ctx_spawn.parent_root_id.clone(),
                depth: ctx_spawn.plan.depth,
                role: ctx_spawn.role.as_str().to_owned(),
                spawn_allowed: ctx_spawn.plan.spawn_allowed,
            },
        )
        .await
        .map_err(|error| store_error(&error))?;

    runtime
        .emit(
            &child,
            &ctx_spawn.parent_info.location.directory,
            oc_types::payload::SessionCreated {
                session_id: SessionId::from_wire(child.clone()),
                project_id: ctx_spawn.parent_info.project_id.clone(),
                location: ctx_spawn.parent_info.location.clone(),
                subpath: ctx_spawn.parent_info.subpath.clone(),
                parent_id: ctx_spawn.parent_id.clone().map(SessionId::from_wire),
                slug: format!("subagent-{}", &child[child.len().saturating_sub(6)..]),
                title: Some(description.to_owned()),
                agent: Some(ctx_spawn.agent.clone()),
                model: ctx_spawn.created_model.clone(),
                metadata: created_metadata,
                permissions: None,
                version: env!("CARGO_PKG_VERSION").to_owned(),
            },
        )
        .await
        .map_err(|error| runtime_error(&error))?;

    let prompt_id = enqueue_prompt(
        runtime,
        &child,
        prompt,
        ctx_spawn
            .peer_id
            .as_deref()
            .or(ctx_spawn.parent_id.as_deref())
            .unwrap_or(&ctx_spawn.caller),
        ctx_spawn.coordinator_id.as_deref(),
    )
    .await?;
    runtime
        .notify(&child)
        .await
        .map_err(|error| runtime_error(&error))?;

    Ok(SpawnedPartitionChild {
        session_id: child,
        prompt_id,
        partition_index: partition.map_or(0, |p| p.index),
        partition_count: partition.map_or(1, |p| p.count),
        files: partition.map(|p| p.files.clone()).unwrap_or_default(),
    })
}
