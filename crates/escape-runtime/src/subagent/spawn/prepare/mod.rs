use escape_subagents::{Policy, SpawnError};
use escape_tools::{ToolContext, ToolError};
use serde_json::Value;

use crate::runtime::Runtime;

pub(in crate::subagent::spawn) mod model_select;
mod notify;

pub(in crate::subagent::spawn) use notify::{create_and_notify_child, reserve_spawn_slots};

use super::{PartitionMeta, SpawnContext};
use crate::subagent::settings::{available_agents_for_flags, requested_role};
use crate::subagent::tree::{load_info, load_node, optional_str, spawn_error, store_error};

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
                escape_tools::code_map::partition_task(ctx, &ctx.directory, prompt, count, 2000)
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
    let (flags, explicit_mode) = crate::subagent::flags::session_flags_and_mode(
        runtime,
        caller,
        parent_info.metadata.as_ref(),
        Some(parent.root_id.as_str()),
    )
    .await;
    let mut settings = crate::subagent::settings::settings(runtime);
    crate::subagent::settings::apply_flags_to_settings(
        &mut settings,
        flags,
        explicit_mode.as_deref(),
    );
    let available = available_agents_for_flags(&runtime.inner.config.config, flags);
    let primary_only = crate::subagent::settings::primary_only_agents(&runtime.inner.config.config);
    let quota_usage = match &settings.models.quota {
        Some(quota) => {
            let window_ms = i64::from(quota.window_hours) * 3_600_000;
            let usage = runtime
                .inner
                .config
                .store
                .model_usage(escape_types::now_millis().saturating_sub(window_ms))
                .await
                .map_err(|error| store_error(&error))?;
            Some(usage)
        }
        None => None,
    };
    Ok(crate::subagent::state::WarmCallerData {
        parent,
        parent_info,
        flags,
        settings,
        available_agents: available,
        primary_only,
        quota_usage,
    })
}

impl Runtime {
    /// Start pre-loading subagent caller metadata while tool-call JSON arguments stream.
    pub(crate) fn prewarm_subagent_caller(&self, caller: &str) {
        let now = escape_types::now_millis();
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
        let now = escape_types::now_millis();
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
    let agent = escape_config::normalize_agent_id(agent);
    let settings = &warm.settings;
    let caller_node = &warm.parent;
    if agent == "heavy" && !warm.flags.heavy.enabled {
        return Err(ToolError::new(
            "HeavyAgentDisabledError: `heavy` subagent is disabled in session flags (enable `flags.heavy.enabled` or run `/heavy on`)",
        ));
    }
    let role = requested_role(input, settings, agent, caller_node.role);
    let directory = warm.parent_info.location.directory.clone();
    if crate::subagent::rules::is_organizer_agent(&caller_node.agent)
        && (crate::subagent::rules::is_organizer_agent(agent)
            || (role == escape_subagents::Role::Coordinator
                && !crate::subagent::rules::is_foreman_agent(agent)))
    {
        return Err(crate::subagent::rules::organizer_nesting_denied(
            runtime,
            caller,
            &directory,
            &caller_node.agent,
            agent,
            role,
        )
        .await);
    }
    if crate::subagent::rules::is_organizer_agent(agent)
        && !crate::subagent::rules::organizer_level_ok(warm.flags)
    {
        return Err(crate::subagent::rules::organizer_level_required(
            runtime,
            caller,
            &directory,
            warm.flags.complex.level,
        )
        .await);
    }
    if crate::subagent::rules::is_foreman_agent(agent) {
        if !warm.flags.effective_foreman_enabled() {
            return Err(
                crate::subagent::rules::foreman_disabled(runtime, caller, &directory).await,
            );
        }
        if crate::subagent::rules::is_foreman_agent(&caller_node.agent) {
            return Err(crate::subagent::rules::foreman_nesting_denied(
                runtime,
                caller,
                &directory,
                &caller_node.agent,
                agent,
            )
            .await);
        }
    }
    let allow_peers = crate::subagent::rules::parse_allow_peers(
        runtime,
        caller,
        &directory,
        caller_node,
        &caller_node.root_id,
        input,
    )
    .await?
    .unwrap_or_default();
    let capabilities =
        match crate::capability::parse_capabilities_input(runtime, caller, input).await {
            Ok(caps) => caps,
            Err(crate::capability::CapabilityInputError::Invalid(message)) => {
                return Err(ToolError::new(format!("InvalidToolInput: {message}")));
            }
            Err(crate::capability::CapabilityInputError::Denied(denial)) => {
                return Err(crate::subagent::rules::deny(
                    runtime,
                    caller,
                    &directory,
                    "PermissionDeniedError",
                    *denial,
                )
                .await);
            }
        };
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
            if caller_node.role == escape_subagents::Role::Coordinator
                && caller_node.coordinator_id.is_none()
                && caller_node.parent_id.is_some()
                && (role != escape_subagents::Role::Coordinator
                    || (agent == "foreman" && caller_node.agent != "foreman"))
            {
                SpawnPlacement::Parent
            } else if role == escape_subagents::Role::Coordinator
                && caller_node.role != escape_subagents::Role::Coordinator
            {
                SpawnPlacement::Peer
            } else {
                SpawnPlacement::Child
            }
        }
        Some(Value::String(val)) => match val.trim() {
            "parent" => {
                if caller_node.role != escape_subagents::Role::Coordinator
                    || caller_node.coordinator_id.is_some()
                {
                    return Err(ToolError::new(
                        "SpawnForbiddenError: only top-level coordinator sessions may attach workers to their parent session",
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
                if role != escape_subagents::Role::Coordinator {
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

    let selected = model_select::select_child_model(model_select::SelectModelParams {
        runtime,
        agent,
        input,
        warm,
        caller_node,
        parent: &parent,
        parent_info: &parent_info,
        settings,
    })
    .await?;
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
        model_value: selected.model_value,
        created_model: selected.created_model,
        model_source: selected.source,
        quota_snapshot: selected.quota_snapshot,
        key_health: selected.key_health,
        rejected_models: selected.rejected_models,
        role,
        lane,
        group,
        allow_peers,
        capabilities,
    })
}
