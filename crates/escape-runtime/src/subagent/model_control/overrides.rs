use std::collections::BTreeMap;

use escape_store::SessionPatch;
use escape_subagents::{Policy, Role};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use escape_types::payload::SessionModelSelected;
use escape_types::{ModelRef, SessionId};
use serde_json::{Map, Value, json};

use crate::runtime::Runtime;

use super::settings::{load_settings, model_defaults_for_agent, model_value, normalize_model_ref};
use super::tree::{
    load_info, load_node, load_tree, optional_bool, optional_str, required_str, runtime_error,
    store_error, write_error,
};

/// Durable session-tree subagent model overrides persisted under
/// `metadata.subagentModelOverrides` on the root session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct SubagentModelOverrides {
    pub(crate) default_model: Option<String>,
    pub(crate) key: Option<String>,
    pub(crate) agents: BTreeMap<String, String>,
}

impl SubagentModelOverrides {
    #[must_use]
    pub(crate) fn is_empty(&self) -> bool {
        self.default_model.is_none() && self.key.is_none() && self.agents.is_empty()
    }

    #[must_use]
    pub(crate) fn for_agent(&self, agent: &str) -> Option<&str> {
        let canonical = escape_config::normalize_agent_id(agent);
        self.agents
            .get(canonical)
            .map(String::as_str)
            .or(self.default_model.as_deref())
    }

    #[must_use]
    pub(crate) fn allows_reference(&self, reference: &str) -> bool {
        let norm = normalize_model_ref(reference);
        self.default_model
            .as_deref()
            .is_some_and(|m| normalize_model_ref(m) == norm)
            || self.agents.values().any(|m| normalize_model_ref(m) == norm)
    }

    #[must_use]
    pub(crate) fn to_json(&self) -> Value {
        let mut map = Map::new();
        if let Some(default_model) = &self.default_model {
            map.insert("default".to_owned(), Value::String(default_model.clone()));
        }
        if let Some(key) = &self.key {
            map.insert("key".to_owned(), Value::String(key.clone()));
        }
        if !self.agents.is_empty() {
            let mut agents = Map::new();
            for (agent, model) in &self.agents {
                agents.insert(agent.clone(), Value::String(model.clone()));
            }
            map.insert("agents".to_owned(), Value::Object(agents));
        }
        Value::Object(map)
    }
}

pub(crate) fn overrides_from_map(metadata: Option<&Map<String, Value>>) -> SubagentModelOverrides {
    let Some(obj) = metadata
        .and_then(|meta| meta.get("subagentModelOverrides"))
        .and_then(Value::as_object)
    else {
        return SubagentModelOverrides::default();
    };
    let default_model = obj
        .get("default")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let key = obj
        .get("key")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut agents = BTreeMap::new();
    if let Some(map) = obj.get("agents").and_then(Value::as_object) {
        for (agent, val) in map {
            if let Some(model) = val.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let canonical = escape_config::normalize_agent_id(agent).to_owned();
                agents.insert(canonical, model.to_owned());
            }
        }
    }
    SubagentModelOverrides {
        default_model,
        key,
        agents,
    }
}

pub(crate) fn overrides_from_metadata(metadata: Option<&Value>) -> SubagentModelOverrides {
    overrides_from_map(metadata.and_then(Value::as_object))
}

pub(crate) fn write_overrides_metadata(
    metadata: &mut Map<String, Value>,
    overrides: &SubagentModelOverrides,
) {
    if overrides.is_empty() {
        metadata.remove("subagentModelOverrides");
    } else {
        metadata.insert("subagentModelOverrides".to_owned(), overrides.to_json());
    }
}

pub(crate) async fn load_tree_model_overrides(
    runtime: &Runtime,
    root_id: &str,
) -> SubagentModelOverrides {
    runtime
        .inner
        .config
        .store
        .get_session(root_id)
        .await
        .ok()
        .flatten()
        .map(|row| overrides_from_metadata(row.get("metadata")))
        .unwrap_or_default()
}

pub(crate) async fn root_session_model_ref(runtime: &Runtime, root_id: &str) -> Option<String> {
    let row = runtime
        .inner
        .config
        .store
        .get_session(root_id)
        .await
        .ok()
        .flatten()?;
    let info = Runtime::parse_session(&row).ok()?;
    info.model.map(|m| m.to_reference())
}

#[derive(Debug, Clone)]
pub(super) struct SubagentModelTool {
    pub(super) runtime: Runtime,
}
