use std::collections::HashSet;

use escape_store::SessionNodeRow;
use escape_tools::ToolError;
use serde_json::Value;

use crate::runtime::Runtime;
use crate::subagent::tree::{load_node, store_error};

use super::wait::WakeReason;

pub(super) fn active_watcher_children(runtime: &Runtime, caller: &str) -> HashSet<String> {
    let state = runtime.inner.subagents.lock().expect("subagent state");
    state
        .active_watchers
        .keys()
        .filter(|(parent, _)| parent == caller)
        .map(|(_, child)| child.clone())
        .collect()
}

async fn coordinator_busy_scope(
    runtime: &Runtime,
    caller: &str,
    target_ids: Option<&HashSet<String>>,
) -> Option<BusyScope> {
    let caller_node = load_node(runtime, caller).await.ok()?;
    let coordinator_parent = (caller_node.role == escape_subagents::Role::Coordinator)
        .then(|| caller_node.parent_id.clone())
        .flatten();
    snapshot_busy_scope(runtime, caller, coordinator_parent.as_deref(), target_ids)
        .await
        .ok()
}

pub(in crate::subagent) async fn has_busy_coordinated_child(
    runtime: &Runtime,
    caller: &str,
) -> bool {
    coordinator_busy_scope(runtime, caller, None)
        .await
        .is_some_and(|scope| !scope.all_active.is_empty())
}

/// Minimum recent progress age across a coordinator's actively running
/// children/workers, so healthy worker activity prevents coordinator inactivity
/// timeouts while the coordinator awaits its wave.
pub(in crate::subagent) async fn coordinator_min_progress_age(
    runtime: &Runtime,
    caller: &str,
) -> Option<std::time::Duration> {
    let scope = coordinator_busy_scope(runtime, caller, None).await?;
    scope
        .all_active
        .iter()
        .filter_map(|id| runtime.last_progress_age(id))
        .min()
}

pub(in crate::subagent) async fn has_busy_harness_child(
    runtime: &Runtime,
    caller: &str,
    target_ids: Option<&HashSet<String>>,
) -> bool {
    let Some(scope) = coordinator_busy_scope(runtime, caller, target_ids).await else {
        return false;
    };
    let store = &runtime.inner.config.store;
    for child_id in scope.watched {
        let Ok(Some(node)) = store.session_node(&child_id).await else {
            continue;
        };
        if let Some(model_ref) = node
            .model
            .as_deref()
            .and_then(|raw| raw.split_once('/'))
            .map(|(provider, id)| {
                let clean_id = id.split('#').next().unwrap_or(id);
                escape_types::ModelRef::new(provider, clean_id)
            })
            && runtime.model_uses_harness(&model_ref)
        {
            return true;
        }
    }
    false
}

pub(super) async fn direct_and_peer_children(
    store: &escape_store::Store,
    session_id: &str,
) -> Result<Vec<SessionNodeRow>, ToolError> {
    let mut rows = store
        .children(session_id)
        .await
        .map_err(|error| store_error(&error))?;
    let peers = store
        .peers(session_id)
        .await
        .map_err(|error| store_error(&error))?;
    let mut seen: HashSet<String> = rows.iter().map(|row| row.id.clone()).collect();
    for peer in peers {
        if seen.insert(peer.id.clone()) {
            rows.push(peer);
        }
    }
    rows.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(rows)
}

pub(super) async fn siblings_of(
    store: &escape_store::Store,
    parent_id: &str,
    caller: &str,
) -> Result<Vec<SessionNodeRow>, ToolError> {
    let mut rows: Vec<SessionNodeRow> = direct_and_peer_children(store, parent_id)
        .await?
        .into_iter()
        .filter(|row| row.id != caller && row.peer_id.as_deref() != Some(caller))
        .collect();
    rows.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(rows)
}

pub(super) async fn evaluate_roster_children(
    runtime: &Runtime,
    caller: &str,
    coordinator_parent: Option<&str>,
    busy_ids: &HashSet<String>,
    wait_all: bool,
) -> Result<(Vec<String>, Option<WakeReason>), ToolError> {
    let store = &runtime.inner.config.store;
    let mut tracked = direct_and_peer_children(store, caller).await?;
    if let Some(parent_id) = coordinator_parent {
        let siblings = siblings_of(store, parent_id, caller).await?;
        tracked.extend(
            siblings
                .into_iter()
                .filter(|row| busy_ids.contains(&row.id)),
        );
    }
    let watched = active_watcher_children(runtime, caller);
    let mut retrying = HashSet::new();
    for id in busy_ids {
        if runtime.has_pending_retry(id).await {
            retrying.insert(id.as_str());
        }
    }
    let is_still_active = |id: &str| {
        watched.contains(id)
            || retrying.contains(id)
            || tracked
                .iter()
                .any(|child| child.id == id && child.status == "busy")
    };
    let mut settled_ids: Vec<String> = busy_ids
        .iter()
        .filter(|id| !is_still_active(id))
        .cloned()
        .collect();
    settled_ids.sort();
    let all_done = wait_all && !busy_ids.iter().any(|id| is_still_active(id));
    if all_done {
        return Ok((settled_ids, Some(WakeReason::AllSettled)));
    }
    if !wait_all && !settled_ids.is_empty() {
        return Ok((settled_ids, Some(WakeReason::ChildSettled)));
    }
    Ok((settled_ids, None))
}

pub(super) struct BusyScope {
    pub(super) watched: HashSet<String>,
    pub(super) all_active: HashSet<String>,
}

pub(super) async fn snapshot_busy_scope(
    runtime: &Runtime,
    caller: &str,
    coordinator_parent: Option<&str>,
    target_ids: Option<&HashSet<String>>,
) -> Result<BusyScope, ToolError> {
    let store = &runtime.inner.config.store;
    let initial_children = direct_and_peer_children(store, caller).await?;
    let watched = active_watcher_children(runtime, caller);
    let mut all_active = HashSet::new();
    for child in initial_children {
        if child.status == "busy"
            || watched.contains(&child.id)
            || runtime.has_pending_retry(&child.id).await
        {
            all_active.insert(child.id);
        }
    }
    if let Some(parent_id) = coordinator_parent {
        let siblings = siblings_of(store, parent_id, caller).await?;
        for sibling in siblings {
            let is_busy_or_watched = sibling.status == "busy"
                || watched.contains(&sibling.id)
                || runtime.has_pending_retry(&sibling.id).await;
            if !is_busy_or_watched {
                continue;
            }
            let owned_by_coordinator = watched.contains(&sibling.id)
                || target_ids.is_some_and(|wanted| wanted.contains(&sibling.id))
                || store
                    .get_session(&sibling.id)
                    .await
                    .ok()
                    .flatten()
                    .and_then(|obj| {
                        obj.pointer("/metadata/coordinatorID")
                            .and_then(Value::as_str)
                            .map(|coord| coord == caller)
                    })
                    == Some(true);
            if owned_by_coordinator {
                all_active.insert(sibling.id);
            }
        }
    }
    let watched_ids = all_active
        .iter()
        .filter(|id| target_ids.is_none_or(|wanted| wanted.contains(*id)))
        .cloned()
        .collect();
    Ok(BusyScope {
        watched: watched_ids,
        all_active,
    })
}
