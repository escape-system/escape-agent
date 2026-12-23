//! Explicit sibling-messaging grants (`allow_peers`) metadata read/write and
//! spawn/continuation validation.

use escape_subagents::{Role, SessionNode};
use escape_tools::ToolError;
use escape_types::{PolicyAlternative, PolicyDenial};
use serde_json::{Map, Value, json};

use crate::runtime::Runtime;

use super::rules::{deny, is_organizer_agent};
use super::tree::store_error;

/// Read `subagent.allowPeers` from session metadata (nested object canonical,
/// legacy dotted key accepted).
pub(crate) fn allow_peers_from_metadata(metadata: Option<&Value>) -> Vec<String> {
    let Some(object) = metadata.and_then(Value::as_object) else {
        return Vec::new();
    };
    let array = object
        .get("subagent")
        .and_then(|value| value.get("allowPeers"))
        .and_then(Value::as_array)
        .or_else(|| object.get("subagent.allowPeers").and_then(Value::as_array));
    array
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|item| !item.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default()
}

/// Store `subagent.allowPeers` in a metadata object (removing it when empty).
pub(crate) fn write_allow_peers_metadata(metadata: &mut Map<String, Value>, peers: &[String]) {
    metadata.remove("subagent.allowPeers");
    if peers.is_empty() {
        if let Some(subagent) = metadata.get_mut("subagent").and_then(Value::as_object_mut) {
            subagent.remove("allowPeers");
            if subagent.is_empty() {
                metadata.remove("subagent");
            }
        }
        return;
    }
    let entry = metadata
        .entry("subagent".to_owned())
        .or_insert_with(|| Value::Object(Map::new()));
    if !entry.is_object() {
        *entry = Value::Object(Map::new());
    }
    if let Some(subagent) = entry.as_object_mut() {
        subagent.insert("allowPeers".to_owned(), json!(peers));
    }
}

fn can_grant_allow_peers(caller: &SessionNode) -> bool {
    caller.depth == 0
        || matches!(caller.role, Role::Primary | Role::Coordinator)
        || is_organizer_agent(&caller.agent)
}

/// Parse, authorize, and validate the optional `allow_peers` spawn input.
/// Returns `None` when the input omits the field, `Some(vec![])` when present
/// and empty (clears grants on a continuation).
pub(crate) async fn parse_allow_peers(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    caller_node: &SessionNode,
    root_id: &str,
    input: &Value,
) -> Result<Option<Vec<String>>, ToolError> {
    let Some(raw) = input.get("allow_peers").filter(|value| !value.is_null()) else {
        return Ok(None);
    };
    let items = raw.as_array().ok_or_else(|| {
        ToolError::new(
            "InvalidToolInput: allow_peers must be an array of session ids (`ses_...`), `agent:<id>`, `group:<name>`, or `*`",
        )
    })?;
    if !can_grant_allow_peers(caller_node) {
        if items.is_empty() {
            // Strict/grammar LLMs often auto-populate optional array fields
            // with `[]`; treat an empty list from a non-coordinator as absent.
            return Ok(None);
        }
        let denial = PolicyDenial::new(
            "peer_messaging_denied",
            "subagent.spawn",
            "allow_peers",
            PolicyAlternative::delegate(
                "organizer",
                "Ask your organizer to spawn you with allow_peers targeting the peer.",
            ),
            format!(
                "session {} ({}) may not set allow_peers; only organizer/coordinator/root sessions may grant peer messaging",
                caller_node.id, caller_node.agent
            ),
            "builtin",
        )
        .with_tool("subagent");
        return Err(deny(runtime, session, directory, "SpawnForbiddenError", denial).await);
    }
    let mut peers: Vec<String> = Vec::new();
    for item in items {
        let raw = item.as_str().map(str::trim).ok_or_else(|| {
            ToolError::new(
                "InvalidToolInput: allow_peers entries must be strings (`ses_...`, `agent:<id>`, `group:<name>`, or `*`)",
            )
        })?;
        if raw.is_empty() {
            return Err(ToolError::new(
                "InvalidToolInput: allow_peers entries must not be empty",
            ));
        }
        let normalized = if raw == "*" {
            "*".to_owned()
        } else if let Some(agent) = raw.strip_prefix("agent:") {
            let trimmed = agent.trim();
            if trimmed.is_empty() {
                return Err(ToolError::new(
                    "InvalidToolInput: allow_peers agent target must name an agent id",
                ));
            }
            let canonical = escape_config::normalize_agent_id(trimmed).to_owned();
            if runtime.inner.config.config.agent(&canonical).is_none() {
                return Err(ToolError::new(format!(
                    "InvalidToolInput: allow_peers agent target `{canonical}` is not a configured agent"
                )));
            }
            format!("agent:{canonical}")
        } else if let Some(group) = raw.strip_prefix("group:") {
            let trimmed = group.trim();
            if trimmed.is_empty() {
                return Err(ToolError::new(
                    "InvalidToolInput: allow_peers group target must name a group label",
                ));
            }
            format!("group:{trimmed}")
        } else if raw.starts_with("ses_") && raw.len() > 4 {
            let node = runtime
                .inner
                .config
                .store
                .session_node(raw)
                .await
                .map_err(|error| store_error(&error))?;
            match node {
                Some(node) if node.root_id == root_id => raw.to_owned(),
                Some(_) => {
                    return Err(ToolError::new(format!(
                        "InvalidToolInput: allow_peers session `{raw}` is outside this session tree"
                    )));
                }
                None => {
                    return Err(ToolError::new(format!(
                        "InvalidToolInput: allow_peers session `{raw}` does not exist in this session tree"
                    )));
                }
            }
        } else {
            return Err(ToolError::new(format!(
                "InvalidToolInput: allow_peers entry `{raw}` must be a session id (`ses_...`), `agent:<id>`, `group:<name>`, or `*`"
            )));
        };
        if !peers.contains(&normalized) {
            peers.push(normalized);
        }
    }
    Ok(Some(peers))
}
