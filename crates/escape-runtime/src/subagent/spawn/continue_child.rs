use escape_subagents::Policy;
use escape_tools::{ToolError, ToolResult};
use escape_types::WaitStatus;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;

use super::super::state::WarmCallerData;
use super::super::tree::{
    load_info, load_node, load_tree, optional_str, runtime_error, store_error, write_error,
};
use super::super::wait::{
    enqueue_prompt, finish_foreground, register_subagent_wait, spawn_coordinator_watcher_tracked,
    spawn_watcher_tracked,
};

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(super) async fn continue_child(
    runtime: &Runtime,
    caller: &str,
    target: &str,
    prompt: &str,
    description: &str,
    background: bool,
    input: &Value,
    warm: &WarmCallerData,
    cancel: Option<&CancellationToken>,
) -> Result<ToolResult, ToolError> {
    let settings = &warm.settings;
    let caller_node = load_node(runtime, caller).await?;
    let mut target_node = load_node(runtime, target).await?;
    let target_info = load_info(runtime, target).await?;
    let tree = load_tree(runtime, &[caller.to_owned(), target.to_owned()]).await?;
    Policy::new(settings.limits.clone())
        .can_write(&caller_node, &target_node, &tree)
        .map_err(|error| write_error(&error))?;

    let requested_agent = optional_str(input, "agent")
        .map(|agent| escape_config::normalize_agent_id(&agent).to_owned());
    if let Some(req_agent) = requested_agent.as_deref() {
        if req_agent == "heavy" && !warm.flags.heavy.enabled {
            return Err(ToolError::new(
                "HeavyAgentDisabledError: `heavy` subagent is disabled in session flags (enable `flags.heavy.enabled` or run `/heavy on`)",
            ));
        }
        if warm.primary_only.iter().any(|primary| primary == req_agent) {
            return Err(ToolError::new(format!(
                "SpawnForbiddenError: agent `{req_agent}` cannot run as a subagent"
            )));
        }
        if !warm.available_agents.is_empty()
            && !warm.available_agents.iter().any(|agent| agent == req_agent)
        {
            return Err(ToolError::new(format!(
                "SpawnForbiddenError: agent `{req_agent}` is not available for subagent continuation"
            )));
        }
    }
    let effective_agent = requested_agent
        .clone()
        .unwrap_or_else(|| escape_config::normalize_agent_id(&target_node.agent).to_owned());

    let directory = target_info.location.directory.clone();
    let delegated_capabilities =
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
    let requested_role = optional_str(input, "role");
    let effective_is_organizer = crate::subagent::rules::is_organizer_agent(&effective_agent);
    let target_is_organizer = crate::subagent::rules::is_organizer_agent(&target_node.agent);
    let role_promotes_organizer = requested_role
        .as_deref()
        .map(str::trim)
        .is_some_and(|role| role.eq_ignore_ascii_case("coordinator"))
        && !crate::subagent::rules::is_foreman_agent(&effective_agent);
    if crate::subagent::rules::is_organizer_agent(&caller_node.agent)
        && (effective_is_organizer || target_is_organizer || role_promotes_organizer)
    {
        let role = if requested_role
            .as_deref()
            .is_some_and(|role| role.trim().eq_ignore_ascii_case("coordinator"))
        {
            escape_subagents::Role::Coordinator
        } else if requested_role.as_deref().is_some_and(|role| {
            role.trim().eq_ignore_ascii_case("worker") || role.trim() == "subagent"
        }) {
            escape_subagents::Role::Subagent
        } else {
            target_node.role
        };
        return Err(crate::subagent::rules::organizer_nesting_denied(
            runtime,
            caller,
            &directory,
            &caller_node.agent,
            &effective_agent,
            role,
        )
        .await);
    }
    if effective_is_organizer && !crate::subagent::rules::organizer_level_ok(warm.flags) {
        return Err(crate::subagent::rules::organizer_level_required(
            runtime,
            caller,
            &directory,
            warm.flags.complex.level,
        )
        .await);
    }
    let effective_is_foreman = crate::subagent::rules::is_foreman_agent(&effective_agent);
    let target_is_foreman = crate::subagent::rules::is_foreman_agent(&target_node.agent);
    if effective_is_foreman && !warm.flags.effective_foreman_enabled() {
        return Err(crate::subagent::rules::foreman_disabled(runtime, caller, &directory).await);
    }
    if crate::subagent::rules::is_foreman_agent(&caller_node.agent)
        && (effective_is_foreman || target_is_foreman)
    {
        return Err(crate::subagent::rules::foreman_nesting_denied(
            runtime,
            caller,
            &directory,
            &caller_node.agent,
            &effective_agent,
        )
        .await);
    }
    let updated_allow_peers = crate::subagent::rules::parse_allow_peers(
        runtime,
        caller,
        &directory,
        &caller_node,
        &caller_node.root_id,
        input,
    )
    .await?;

    let model_override = super::prepare::model_select::resolve_continuation_model(
        runtime,
        warm,
        &caller_node,
        &target_info,
        &effective_agent,
        input,
    )
    .await?;

    let effective_model = model_override
        .as_ref()
        .and_then(|val| serde_json::from_value::<escape_types::ModelRef>(val.clone()).ok())
        .or_else(|| target_info.model.clone());
    let caller_in_harness = runtime.is_harness_session_active(caller);
    let child_in_harness = effective_model
        .as_ref()
        .is_some_and(|model| runtime.model_uses_harness(model));
    super::guard_sync_harness_deadlock(
        background,
        caller_in_harness,
        child_in_harness,
        &effective_agent,
    )?;

    if let Some(requested_role) = optional_str(input, "role") {
        let (store_role, parsed_role) = match requested_role.trim() {
            "worker" | "subagent" => ("subagent", escape_subagents::Role::Subagent),
            "coordinator" => ("coordinator", escape_subagents::Role::Coordinator),
            other => {
                return Err(ToolError::new(format!(
                    "InvalidToolInput: role must be \"worker\" or \"coordinator\", got {other:?}"
                )));
            }
        };
        let next_spawn_allowed = store_role == "coordinator" && caller_node.spawn_allowed;
        runtime
            .inner
            .config
            .store
            .set_session_policy(target, store_role, next_spawn_allowed)
            .await
            .map_err(|error| store_error(&error))?;
        target_node.role = parsed_role;
    }

    let requested_lane = optional_str(input, "lane");
    let requested_group = optional_str(input, "group").and_then(|g| {
        let trimmed = g.trim();
        if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.to_owned())
        }
    });
    let metadata_patch =
        if requested_lane.is_some() || requested_group.is_some() || updated_allow_peers.is_some() {
            let mut map = target_info.metadata.clone().unwrap_or_default();
            if let Some(lane) = requested_lane {
                map.insert("lane".to_owned(), Value::String(lane));
            }
            if let Some(group) = requested_group {
                map.insert("group".to_owned(), Value::String(group));
            }
            if let Some(allow_peers) = &updated_allow_peers {
                crate::subagent::rules::write_allow_peers_metadata(&mut map, allow_peers);
            }
            Some(Value::Object(map))
        } else {
            None
        };

    if requested_agent.is_some() || model_override.is_some() || metadata_patch.is_some() {
        runtime
            .inner
            .config
            .store
            .patch_session(
                target,
                escape_store::SessionPatch {
                    agent: requested_agent,
                    model: model_override.clone(),
                    metadata: metadata_patch,
                    ..Default::default()
                },
            )
            .await
            .map_err(|error| store_error(&error))?;
    }

    if let Some(grants) = &delegated_capabilities {
        crate::capability::record_delegation(runtime, caller, target, grants)
            .await
            .map_err(ToolError::new)?;
    }

    let coordinator_ref = target_info
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("coordinatorID"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let _ = runtime.cancel_pending_retry(target).await;
    let prompt_id =
        enqueue_prompt(runtime, target, prompt, caller, coordinator_ref.as_deref()).await?;
    runtime
        .notify(target)
        .await
        .map_err(|error| runtime_error(&error))?;
    let child_timeout =
        super::super::wait::effective_child_timeout(settings.timeout, target_node.role);
    let report_target = coordinator_ref.unwrap_or_else(|| caller.to_owned());
    if background {
        let wait =
            register_subagent_wait(runtime, caller, target, false, WaitStatus::Detached).await?;
        let wait_id = wait.id().as_str().to_owned();
        if target_node.role == escape_subagents::Role::Coordinator {
            spawn_coordinator_watcher_tracked(
                runtime.clone(),
                report_target,
                target.to_owned(),
                effective_agent,
                description.to_owned(),
                prompt_id,
                child_timeout,
                wait,
            );
        } else {
            spawn_watcher_tracked(
                runtime.clone(),
                report_target,
                target.to_owned(),
                effective_agent,
                description.to_owned(),
                prompt_id,
                child_timeout,
                wait,
            );
        }
        let mut meta = serde_json::Map::new();
        meta.insert("sessionID".to_owned(), Value::String(target.to_owned()));
        meta.insert("status".to_owned(), Value::String("running".to_owned()));
        meta.insert("waitID".to_owned(), Value::String(wait_id));
        if let Some(model) = model_override {
            meta.insert("model".to_owned(), model);
        }
        let payload = Value::Object(meta);
        return Ok(ToolResult::text(payload.to_string()).with_metadata(payload));
    }
    let wait =
        register_subagent_wait(runtime, caller, target, true, WaitStatus::Foreground).await?;
    let mut running_meta = serde_json::Map::new();
    running_meta.insert(
        "waitID".to_owned(),
        Value::String(wait.id().as_str().to_owned()),
    );
    running_meta.insert("sessionID".to_owned(), Value::String(target.to_owned()));
    running_meta.insert("status".to_owned(), Value::String("running".to_owned()));
    crate::turn::report_tool_progress(running_meta);
    let mut foreground_settings = settings.clone();
    foreground_settings.timeout = child_timeout;
    let mut result = finish_foreground(
        runtime,
        &report_target,
        target,
        &effective_agent,
        description,
        &prompt_id,
        &foreground_settings,
        cancel,
        wait,
    )
    .await?;
    if let Some(model) = model_override {
        let mut map = match result.metadata.take() {
            Some(Value::Object(existing)) => existing,
            _ => serde_json::Map::new(),
        };
        map.insert("model".to_owned(), model);
        result.metadata = Some(Value::Object(map));
    }
    Ok(result)
}
