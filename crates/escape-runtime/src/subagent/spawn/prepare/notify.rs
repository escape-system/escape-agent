use std::time::Duration;

use escape_store::{NewSession, NewSessionTree};
use escape_subagents::BudgetError;
use escape_tools::ToolError;
use escape_types::SessionId;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;

use super::super::{PartitionMeta, SpawnContext, SpawnedPartitionChild};
use crate::subagent::tree::{budget_error, runtime_error, store_error};
use crate::subagent::wait::enqueue_prompt;

pub(in crate::subagent::spawn) struct SpawnSlotGuard {
    runtime: Runtime,
    owner: String,
    count: u32,
    released: bool,
}

impl SpawnSlotGuard {
    pub(in crate::subagent::spawn) fn release(mut self) {
        if !self.released {
            self.released = true;
            self.runtime
                .inner
                .subagents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .release_in_flight(&self.owner, self.count);
        }
    }
}

impl Drop for SpawnSlotGuard {
    fn drop(&mut self) {
        if !self.released {
            self.released = true;
            self.runtime
                .inner
                .subagents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .release_in_flight(&self.owner, self.count);
        }
    }
}

pub(in crate::subagent::spawn) async fn reserve_spawn_slots(
    runtime: &Runtime,
    caller: &str,
    limits: &escape_subagents::Limits,
    active_children: u32,
    count: u32,
    cancel: Option<&CancellationToken>,
) -> Result<SpawnSlotGuard, ToolError> {
    loop {
        let result = {
            let mut state = runtime
                .inner
                .subagents
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let res = state
                .spawn_budget(caller, limits, active_children)
                .try_spawn_batch(count, escape_types::now_millis());
            if res.is_ok() {
                state.reserve_in_flight(caller, count);
            }
            res
        };
        match result {
            Ok(()) => {
                return Ok(SpawnSlotGuard {
                    runtime: runtime.clone(),
                    owner: caller.to_owned(),
                    count,
                    released: false,
                });
            }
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

#[allow(clippy::too_many_lines)]
pub(in crate::subagent::spawn) async fn create_and_notify_child(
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
    if !ctx_spawn.allow_peers.is_empty() {
        crate::subagent::rules::write_allow_peers_metadata(&mut meta, &ctx_spawn.allow_peers);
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
                time_created: escape_types::now_millis(),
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

    if let Some(grants) = &ctx_spawn.capabilities {
        crate::capability::record_delegation(runtime, &ctx_spawn.caller, &child, grants)
            .await
            .map_err(ToolError::new)?;
    }

    runtime
        .emit(
            &child,
            &ctx_spawn.parent_info.location.directory,
            escape_types::payload::SessionCreated {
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
