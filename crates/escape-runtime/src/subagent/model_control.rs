//! `subagent_model`: easy subagent model switching & session-tree default
//! overrides for main/primary sessions and coordinators.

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

#[async_trait::async_trait]
impl Tool for SubagentModelTool {
    fn name(&self) -> &'static str {
        "subagent_model"
    }

    fn description(&self) -> &'static str {
        "Switch the model (and/or credential key) for existing subagents and/or set session-tree default subagent models for future spawns without sending fake prompts. Root/primary and coordinator sessions only. Pass `model: \"self\"` to match your own active model, `model: \"default\"` / `\"clear\"` to clear tree overrides, or an exact `provider/id[#variant]` from `key_health`. Changes to busy subagents take effect automatically on their next step."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "model": {
                    "type": "string",
                    "description": "Target model: `provider/id[#variant]`, `\"self\"` (copy caller's active model), or `\"default\"`/`\"clear\"` (clear tree override)."
                },
                "agent": {
                    "type": "string",
                    "description": "Optional agent role to scope the override/update (`all`, `general`, `explore`, `heavy`, `ui`, `docs`, `organizer`, `foreman`). Omit or pass `all` for the session-tree default."
                },
                "session_ids": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Optional existing subagent/coordinator session IDs in your scope to switch immediately (idle or busy)."
                },
                "apply_to_existing": {
                    "type": "boolean",
                    "description": "When true, also switch all non-archived subagents in your scope (filtered by `agent` when set)."
                },
                "key": {
                    "type": "string",
                    "description": "Optional credential id, label, `auto`, `env`, or `default`."
                }
            },
            "required": ["model"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let runtime = &self.runtime;
        let caller = ctx.session_id.clone();
        let caller_node = load_node(runtime, &caller).await?;
        let caller_info = load_info(runtime, &caller).await?;

        let allowed_caller = (caller_node.depth == 0 && caller_node.role == Role::Primary)
            || caller_node.role == Role::Coordinator;
        if !allowed_caller {
            return Err(ToolError::new(
                "PermissionDeniedError: only primary root or coordinator sessions may call `subagent_model`",
            ));
        }

        let raw_model = required_str(&input, "model")?;
        let requested_agent = optional_str(&input, "agent").and_then(|raw| {
            let trimmed = raw.trim();
            if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("all") {
                None
            } else {
                Some(escape_config::normalize_agent_id(trimmed).to_owned())
            }
        });
        let explicit_sessions = parse_session_ids(&input)?;
        let apply_to_existing = optional_bool(&input, "apply_to_existing").unwrap_or(false);
        let requested_key =
            optional_str(&input, "key").or_else(|| optional_str(&input, "credentialID"));

        let is_clear = matches!(
            raw_model.trim().to_ascii_lowercase().as_str(),
            "default" | "clear" | "reset" | "none"
        );
        if is_clear {
            if !explicit_sessions.is_empty() {
                return Err(ToolError::new(
                    "InvalidToolInput: `model: \"clear\"` clears session-tree default overrides and cannot be combined with explicit `session_ids`; pass a concrete model reference to switch existing sessions",
                ));
            }
            let root_id = caller_node.root_id.clone();
            let root_info = load_info(runtime, &root_id).await?;
            let mut root_meta = root_info.metadata.clone().unwrap_or_default();
            let mut overrides = overrides_from_map(root_info.metadata.as_ref());
            if let Some(agent) = requested_agent.as_deref() {
                overrides.agents.remove(agent);
            } else {
                overrides.default_model = None;
                overrides.key = None;
                overrides.agents.clear();
            }
            write_overrides_metadata(&mut root_meta, &overrides);
            runtime
                .inner
                .config
                .store
                .patch_session(
                    &root_id,
                    SessionPatch {
                        metadata: Some(Value::Object(root_meta)),
                        ..SessionPatch::default()
                    },
                )
                .await
                .map_err(|error| store_error(&error))?;
            let payload = json!({
                "cleared": true,
                "scope": requested_agent.as_deref().unwrap_or("all"),
                "subagentModelOverrides": overrides.to_json(),
            });
            return Ok(ToolResult::text(payload.to_string()).with_metadata(payload));
        }

        let target_model_ref = if raw_model.trim().eq_ignore_ascii_case("self") {
            caller_info
                .model
                .as_ref()
                .map(ModelRef::to_reference)
                .or_else(|| caller_node.model.clone())
                .or_else(|| runtime.inner.config.config.model())
                .ok_or_else(|| {
                    ToolError::new(
                        "ModelUnavailableError: caller session has no active model to copy (`model: \"self\"`)",
                    )
                })?
        } else {
            raw_model.trim().to_owned()
        };

        let settings = load_settings(&runtime.inner.config.config);
        if let Some(error) = &settings.models.error {
            return Err(ToolError::new(format!("ModelsConfigError: {error}")));
        }
        let catalog = runtime.inner.config.catalog.current();
        let harness = runtime.harness_turn();

        let mut mv = match model_value(
            &target_model_ref,
            &catalog,
            &runtime.inner.config.client,
            harness.as_deref(),
        ) {
            Ok(val) => val,
            Err(err) => {
                let suggestions = fuzzy_model_suggestions(runtime, &target_model_ref);
                if suggestions.is_empty() {
                    return Err(err);
                }
                return Err(ToolError::new(format!(
                    "{} — did you mean one of: {}? Call `key_health(include_models=true, query=\"...\")` to inspect connected models.",
                    err.message,
                    suggestions.join(", ")
                )));
            }
        };

        let provider_id = mv
            .get("providerID")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        let canonical_ref = {
            let parsed: ModelRef = serde_json::from_value(mv.clone())
                .map_err(|e| ToolError::new(format!("InvalidModelState: {e}")))?;
            parsed.to_reference()
        };

        // Respect opt-in coordinator restriction when configured, always
        // allowing root's own active model and existing tree overrides.
        if caller_node.role == Role::Coordinator {
            let role_name = requested_agent.as_deref().unwrap_or("general");
            let defaults =
                model_defaults_for_agent(&runtime.inner.config.config, &settings, role_name);
            let root_model = root_session_model_ref(runtime, &caller_node.root_id).await;
            let tree_overrides = load_tree_model_overrides(runtime, &caller_node.root_id).await;
            if let Some(allowed) = settings
                .models
                .coordinator_allowlist_for(role_name, &defaults)
            {
                let req_norm = normalize_model_ref(&canonical_ref);
                let allowed_by_list = allowed.iter().any(|c| normalize_model_ref(c) == req_norm);
                let allowed_by_root = root_model
                    .as_deref()
                    .is_some_and(|m| normalize_model_ref(m) == req_norm);
                let allowed_by_override = tree_overrides.allows_reference(&canonical_ref);
                if !allowed_by_list && !allowed_by_root && !allowed_by_override {
                    return Err(ToolError::new(format!(
                        "ModelPolicyError: coordinator cannot select unlisted model `{canonical_ref}` for `{role_name}`; choose from: {}",
                        allowed.join(", ")
                    )));
                }
            }
        }

        let same_provider_as_caller = caller_info
            .model
            .as_ref()
            .is_some_and(|m| m.provider_id.eq_ignore_ascii_case(&provider_id));
        let chosen_credential = runtime
            .resolve_spawn_credential(
                &provider_id,
                requested_key.as_deref(),
                caller_info
                    .model
                    .as_ref()
                    .filter(|_| same_provider_as_caller),
                same_provider_as_caller && caller_node.role != Role::Coordinator,
            )
            .await
            .map_err(ToolError::new)?;
        if let Some(cid) = chosen_credential.as_ref()
            && let Some(obj) = mv.as_object_mut()
        {
            obj.insert("credentialID".to_owned(), Value::String(cid.clone()));
        }
        let next_model_ref: ModelRef = serde_json::from_value(mv.clone())
            .map_err(|e| ToolError::new(format!("InvalidModelState: {e}")))?;

        // Update tree-level defaults when no explicit session_ids were targeted
        // (or when `agent` was explicitly specified).
        let should_update_tree_defaults = explicit_sessions.is_empty() || requested_agent.is_some();
        let mut updated_overrides: Option<SubagentModelOverrides> = None;
        if should_update_tree_defaults {
            let root_id = caller_node.root_id.clone();
            let root_info = load_info(runtime, &root_id).await?;
            let mut root_meta = root_info.metadata.clone().unwrap_or_default();
            let mut overrides = overrides_from_map(root_info.metadata.as_ref());
            if let Some(agent) = requested_agent.as_deref() {
                overrides
                    .agents
                    .insert(agent.to_owned(), canonical_ref.clone());
            } else {
                overrides.default_model = Some(canonical_ref.clone());
                if let Some(key) = requested_key.as_ref() {
                    overrides.key = Some(key.clone());
                }
            }
            write_overrides_metadata(&mut root_meta, &overrides);
            runtime
                .inner
                .config
                .store
                .patch_session(
                    &root_id,
                    SessionPatch {
                        metadata: Some(Value::Object(root_meta)),
                        ..SessionPatch::default()
                    },
                )
                .await
                .map_err(|error| store_error(&error))?;
            updated_overrides = Some(overrides);
        }

        // Collect target existing sessions to patch.
        let mut target_ids: Vec<String> = explicit_sessions;
        if apply_to_existing {
            let tree_rows = runtime
                .inner
                .config
                .store
                .session_tree(&caller_node.root_id, 4096)
                .await
                .map_err(|error| store_error(&error))?;
            let policy = Policy::new(settings.limits.clone());
            for row in tree_rows {
                if row.id == caller || row.id == caller_node.root_id || row.status == "archived" {
                    continue;
                }
                if let Some(filter_agent) = requested_agent.as_deref()
                    && escape_config::normalize_agent_id(&row.agent) != filter_agent
                {
                    continue;
                }
                if target_ids.contains(&row.id) {
                    continue;
                }
                let Ok(candidate_node) = load_node(runtime, &row.id).await else {
                    continue;
                };
                let Ok(tree) = load_tree(runtime, &[caller.clone(), row.id.clone()]).await else {
                    continue;
                };
                if policy
                    .can_write(&caller_node, &candidate_node, &tree)
                    .is_ok()
                {
                    target_ids.push(row.id);
                }
            }
        }

        let policy = Policy::new(settings.limits.clone());
        let mut updated_sessions = Vec::new();
        for sid in target_ids {
            let target_node = load_node(runtime, &sid).await?;
            let target_info = load_info(runtime, &sid).await?;
            let tree = load_tree(runtime, &[caller.clone(), sid.clone()]).await?;
            policy
                .can_write(&caller_node, &target_node, &tree)
                .map_err(|error| write_error(&error))?;
            let previous = target_info.model.clone();
            runtime
                .inner
                .config
                .store
                .patch_session(
                    &sid,
                    SessionPatch {
                        model: Some(mv.clone()),
                        ..SessionPatch::default()
                    },
                )
                .await
                .map_err(|error| store_error(&error))?;
            runtime
                .emit(
                    &sid,
                    &target_info.location.directory,
                    SessionModelSelected {
                        session_id: SessionId::from_wire(sid.clone()),
                        model: next_model_ref.clone(),
                        previous,
                    },
                )
                .await
                .map_err(|error| runtime_error(&error))?;
            updated_sessions.push(json!({
                "sessionID": sid,
                "agent": target_node.agent,
                "status": target_node.state.as_str(),
            }));
        }

        let mut payload = Map::new();
        payload.insert("model".to_owned(), Value::String(canonical_ref));
        if let Some(cid) = chosen_credential {
            payload.insert("credentialID".to_owned(), Value::String(cid));
        }
        if let Some(overrides) = updated_overrides {
            payload.insert("subagentModelOverrides".to_owned(), overrides.to_json());
        }
        if !updated_sessions.is_empty() {
            payload.insert("updatedSessions".to_owned(), Value::Array(updated_sessions));
        }
        let body = Value::Object(payload);
        Ok(ToolResult::text(body.to_string()).with_metadata(body))
    }
}

fn parse_session_ids(input: &Value) -> Result<Vec<String>, ToolError> {
    let Some(raw) = input.get("session_ids").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let arr = raw.as_array().ok_or_else(|| {
        ToolError::new("InvalidToolInput: `session_ids` must be an array of strings")
    })?;
    let mut out = Vec::with_capacity(arr.len());
    for item in arr {
        let Some(s) = item.as_str() else {
            return Err(ToolError::new(
                "InvalidToolInput: `session_ids` entries must be strings",
            ));
        };
        let trimmed = s.trim();
        if !trimmed.is_empty() && !out.iter().any(|existing| existing == trimmed) {
            out.push(trimmed.to_owned());
        }
    }
    Ok(out)
}

fn fuzzy_model_suggestions(runtime: &Runtime, query: &str) -> Vec<String> {
    let needle = query.trim().to_ascii_lowercase();
    let tokens: Vec<&str> = needle
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|t| t.len() >= 2)
        .collect();
    let catalog = runtime.inner.config.catalog.current();
    let mut models = catalog.models();
    models.extend(runtime.inner.config.client.dynamic_models());
    if let Some(harness) = runtime.harness_turn() {
        models.extend(harness.dynamic_models());
    }
    let mut scored: Vec<(usize, String)> = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for m in models {
        if !m.enabled || !m.capabilities.tools {
            continue;
        }
        let reference = format!("{}/{}", m.provider_id, m.id);
        let lower = format!(
            "{} {}",
            reference.to_ascii_lowercase(),
            m.name.to_ascii_lowercase()
        );
        if !seen.insert(reference.clone()) {
            continue;
        }
        let score = if lower.contains(&needle) {
            100
        } else {
            tokens.iter().filter(|tok| lower.contains(**tok)).count()
        };
        if score > 0 {
            scored.push((score, reference));
        }
    }
    scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    scored.into_iter().take(6).map(|(_, r)| r).collect()
}
