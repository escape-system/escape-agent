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
