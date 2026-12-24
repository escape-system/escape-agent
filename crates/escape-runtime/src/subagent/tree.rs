use std::collections::BTreeMap;

use escape_store::SessionNodeRow;
use escape_subagents::{MessageError, NodeState, Role, SpawnError, WriteError};
use escape_tools::ToolError;
use escape_types::SessionInfo;
use serde_json::Value;

use crate::runtime::Runtime;

use super::digest::{DIGEST_ANCESTOR_STEPS, MAX_ANCESTOR_STEPS};

fn node_from_row(row: &SessionNodeRow) -> escape_subagents::SessionNode {
    escape_subagents::SessionNode {
        id: row.id.clone(),
        parent_id: row.peer_id.clone().or_else(|| row.parent_id.clone()),
        root_id: row.root_id.clone(),
        depth: row.depth,
        role: Role::from_column(&row.role).unwrap_or(Role::Subagent),
        spawn_allowed: row.spawn_allowed,
        child_count: row.child_count,
        agent: row.agent.clone(),
        model: row.model.clone(),
        state: NodeState::from_status(&row.status).unwrap_or(NodeState::Idle),
        allow_peers: Vec::new(),
        coordinator_id: row.coordinator_id.clone(),
        peer_id: row.peer_id.clone(),
        group: None,
    }
}

pub(crate) async fn load_node(
    runtime: &Runtime,
    id: &str,
) -> Result<escape_subagents::SessionNode, ToolError> {
    let row = runtime
        .inner
        .config
        .store
        .session_node(id)
        .await
        .map_err(|error| store_error(&error))?
        .as_ref()
        .map(node_from_row)
        .ok_or_else(|| {
            ToolError::new(format!("SessionNotFoundError: session {id} does not exist"))
        })?;
    let mut node = row;
    if let Some(session_row) = runtime
        .inner
        .config
        .store
        .get_session(id)
        .await
        .map_err(|error| store_error(&error))?
    {
        let meta = session_row.get("metadata");
        node.allow_peers = super::allow_peers::allow_peers_from_metadata(meta);
        if node.coordinator_id.is_none() {
            node.coordinator_id = meta
                .and_then(|m| m.get("coordinatorID"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        if node.peer_id.is_none() {
            node.peer_id = meta
                .and_then(|m| m.get("peerID"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
        }
        node.group = meta
            .and_then(|m| m.get("group"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
    }
    Ok(node)
}

pub(crate) async fn load_info(runtime: &Runtime, id: &str) -> Result<SessionInfo, ToolError> {
    let value = runtime
        .inner
        .config
        .store
        .get_session(id)
        .await
        .map_err(|error| store_error(&error))?
        .ok_or_else(|| {
            ToolError::new(format!("SessionNotFoundError: session {id} does not exist"))
        })?;
    Runtime::parse_session(&value).map_err(|error| ToolError::new(error.to_string()))
}

pub(super) fn store_error(error: &escape_store::StoreError) -> ToolError {
    ToolError::new(format!("StoreError: {error}"))
}

/// Only the caller itself, one of its descendants, or (when caller is a
/// `coordinator`) an in-scope sibling/descendant may be summarized, so a
/// worker can never read a sibling, an ancestor, or an unrelated transcript.
pub(super) async fn authorize_digest(
    runtime: &Runtime,
    caller: &str,
    target: &str,
) -> Result<(), ToolError> {
    if target == caller {
        return Ok(());
    }
    let store = &runtime.inner.config.store;
    let mut cursor = store
        .session_node(target)
        .await
        .map_err(|error| store_error(&error))?
        .and_then(|row| row.peer_id.or(row.parent_id));
    for _ in 0..DIGEST_ANCESTOR_STEPS {
        let Some(current) = cursor.take() else {
            break;
        };
        if current == caller {
            return Ok(());
        }
        cursor = store
            .session_node(&current)
            .await
            .map_err(|error| store_error(&error))?
            .and_then(|row| row.peer_id.or(row.parent_id));
    }
    let caller_node = load_node(runtime, caller).await?;
    if caller_node.role == Role::Coordinator {
        let target_node = load_node(runtime, target).await?;
        let tree = load_tree(runtime, &[caller.to_owned(), target.to_owned()]).await?;
        if escape_subagents::Policy::default()
            .can_write(&caller_node, &target_node, &tree)
            .is_ok()
        {
            return Ok(());
        }
    }
    Err(ToolError::new(format!(
        "DigestScopeError: session {target} is outside your subtree"
    )))
}

/// Load `ids` plus every ancestor into a tree usable by the policy checks.
pub(crate) async fn load_tree(
    runtime: &Runtime,
    ids: &[String],
) -> Result<BTreeMap<String, escape_subagents::SessionNode>, ToolError> {
    let store = &runtime.inner.config.store;
    let mut tree = BTreeMap::new();
    for id in ids {
        let mut cursor = Some(id.clone());
        for _ in 0..MAX_ANCESTOR_STEPS {
            let Some(current) = cursor.take() else {
                break;
            };
            if tree.contains_key(&current) {
                break;
            }
            let Some(row) = store
                .session_node(&current)
                .await
                .map_err(|error| store_error(&error))?
            else {
                break;
            };
            let mut node = node_from_row(&row);
            if let Some(session_row) = store
                .get_session(&current)
                .await
                .map_err(|error| store_error(&error))?
            {
                let meta = session_row.get("metadata");
                node.allow_peers = super::allow_peers::allow_peers_from_metadata(meta);
                if node.coordinator_id.is_none() {
                    node.coordinator_id = meta
                        .and_then(|m| m.get("coordinatorID"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                if node.peer_id.is_none() {
                    node.peer_id = meta
                        .and_then(|m| m.get("peerID"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                }
                node.group = meta
                    .and_then(|m| m.get("group"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);
                node.parent_id = node.peer_id.clone().or_else(|| row.parent_id.clone());
            }
            cursor = node.peer_id.clone().or_else(|| row.parent_id.clone());
            tree.insert(current, node);
        }
    }
    Ok(tree)
}

pub(super) fn spawn_error(error: &SpawnError) -> ToolError {
    if let SpawnError::OrganizerNestingDenied { child, .. } = error {
        let denial = escape_types::PolicyDenial::new(
            "organizer_nesting_denied",
            "subagent.spawn",
            child,
            escape_types::PolicyAlternative::delegate(
                "engineer",
                "Delegate to the root session or parent coordinator, which may open an organizer.",
            ),
            error.to_string(),
            "builtin",
        )
        .with_tool("subagent");
        return ToolError::new(format!(
            "SpawnForbiddenError: {error} [reason_code=organizer_nesting_denied; {}]",
            denial.alternative.description
        ))
        .with_metadata(serde_json::json!({
            "policy": serde_json::to_value(&denial).unwrap_or(Value::Null),
        }));
    }
    ToolError::new(format!("SpawnForbiddenError: {error}"))
}

pub(crate) fn message_error(error: &MessageError) -> ToolError {
    ToolError::new(format!("SiblingScopeError: {error}"))
}

pub(super) fn write_error(error: &WriteError) -> ToolError {
    ToolError::new(format!("WriteScopeError: {error}"))
}

pub(super) fn budget_error(error: &escape_subagents::BudgetError) -> ToolError {
    ToolError::new(format!("BudgetError: {error}"))
}

pub(super) fn json_error(error: &escape_llm::LlmError) -> ToolError {
    ToolError::new(format!("ModelUnavailableError: {error}"))
}

pub(super) fn required_str(input: &Value, key: &str) -> Result<String, ToolError> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| ToolError::new(format!("InvalidToolInput: {key} is required")))
}

pub(super) fn optional_str(input: &Value, key: &str) -> Option<String> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

pub(super) fn optional_bool(input: &Value, key: &str) -> Option<bool> {
    input.get(key).and_then(Value::as_bool)
}

pub(crate) fn runtime_error(error: &crate::RuntimeError) -> ToolError {
    ToolError::new(format!("RuntimeError: {error}"))
}
