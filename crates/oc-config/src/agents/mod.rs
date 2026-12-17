//! Built-in agents and application of document-level agent configuration.
//!
//! Permissions compose as `built-in defaults ++ document permissions ++
//! per-agent permissions`, so a later, more specific rule wins (docs/14).

mod builtins;
mod markdown;
mod prompts;

use std::path::Path;

use serde_json::{Map, Value};

use crate::permissions::{Effect, PermissionRule, default_rules, expand_home};

pub(crate) use builtins::builtins;
pub(crate) use markdown::apply_markdown;

#[derive(Debug, Clone)]
pub(crate) struct AgentState {
    pub id: String,
    pub name: String,
    pub model: Option<Value>,
    pub system: Option<String>,
    pub description: Option<String>,
    pub mode: String,
    pub hidden: bool,
    pub color: Option<String>,
    pub steps: Option<u64>,
    headers: Map<String, Value>,
    body: Map<String, Value>,
    pub permissions: Vec<PermissionRule>,
}

impl AgentState {
    fn new(id: &str, name: &str, mode: &str) -> Self {
        Self {
            id: id.to_owned(),
            name: name.to_owned(),
            model: None,
            system: None,
            description: None,
            mode: mode.to_owned(),
            hidden: false,
            color: None,
            steps: None,
            headers: Map::new(),
            body: Map::new(),
            permissions: default_rules(),
        }
    }

    fn custom(id: &str) -> Self {
        Self::new(id, id, "primary")
    }

    #[must_use]
    pub(crate) fn is_selectable(&self) -> bool {
        self.mode != "subagent" && !self.hidden
    }

    pub(crate) fn push_document_permissions(&mut self, rules: &[PermissionRule], home: &Path) {
        let mut rules = rules.to_vec();
        expand_home(&mut rules, home);
        self.permissions.extend(rules);
    }

    /// Apply one normalized `agents.<id>` entry from one document.
    pub(crate) fn apply(&mut self, item: &Map<String, Value>, home: &Path) {
        if let Some(model) = item.get("model") {
            self.model = Some(model.clone());
        }
        if let Some(request) = item.get("request").and_then(Value::as_object) {
            if let Some(headers) = request.get("headers").and_then(Value::as_object) {
                for (key, value) in headers {
                    self.headers.insert(key.clone(), value.clone());
                }
            }
            if let Some(body) = request.get("body").and_then(Value::as_object) {
                for (key, value) in body {
                    self.body.insert(key.clone(), value.clone());
                }
            }
        }
        if let Some(value) = item.get("system").and_then(Value::as_str) {
            self.system = Some(value.to_owned());
        }
        if let Some(value) = item.get("description").and_then(Value::as_str) {
            self.description = Some(value.to_owned());
        }
        if let Some(value) = item.get("mode").and_then(Value::as_str) {
            value.clone_into(&mut self.mode);
        }
        if let Some(value) = item.get("hidden").and_then(Value::as_bool) {
            self.hidden = value;
        }
        if let Some(value) = item.get("color").and_then(Value::as_str) {
            self.color = Some(value.to_owned());
        }
        if let Some(value) = item.get("steps").and_then(Value::as_u64) {
            self.steps = Some(value);
        }
        if let Some(value) = item.get("permissions").and_then(Value::as_array) {
            let mut rules = rules_from_values(value);
            expand_home(&mut rules, home);
            self.permissions.extend(rules);
        }
    }

    #[must_use]
    pub(crate) fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("id".to_owned(), Value::String(self.id.clone()));
        map.insert("name".to_owned(), Value::String(self.name.clone()));
        if let Some(model) = &self.model {
            map.insert("model".to_owned(), agent_model_ref(model));
        }
        map.insert(
            "request".to_owned(),
            serde_json::json!({
                "settings": {},
                "headers": Value::Object(self.headers.clone()),
                "body": Value::Object(self.body.clone()),
            }),
        );
        if let Some(system) = &self.system {
            map.insert("system".to_owned(), Value::String(system.clone()));
        }
        if let Some(description) = &self.description {
            map.insert("description".to_owned(), Value::String(description.clone()));
        }
        map.insert("mode".to_owned(), Value::String(self.mode.clone()));
        map.insert("hidden".to_owned(), Value::Bool(self.hidden));
        if let Some(color) = &self.color {
            map.insert("color".to_owned(), Value::String(color.clone()));
        }
        if let Some(steps) = self.steps {
            map.insert("steps".to_owned(), Value::from(steps));
        }
        map.insert(
            "permissions".to_owned(),
            Value::Array(
                self.permissions
                    .iter()
                    .map(|rule| {
                        serde_json::json!({
                            "action": rule.action,
                            "resource": rule.resource,
                            "effect": rule.effect.as_str(),
                        })
                    })
                    .collect(),
            ),
        );
        Value::Object(map)
    }
}

/// Convert a config model selection `{providerID, model, variant?}` into the
/// wire `Agent.Info` model reference `{id, providerID, variant?}`.
fn agent_model_ref(model: &Value) -> Value {
    let Some(object) = model.as_object() else {
        return model.clone();
    };
    let mut map = Map::new();
    if let Some(provider) = object.get("providerID") {
        map.insert("providerID".to_owned(), provider.clone());
    }
    if let Some(id) = object.get("model") {
        map.insert("id".to_owned(), id.clone());
    }
    if let Some(variant) = object.get("variant") {
        map.insert("variant".to_owned(), variant.clone());
    }
    Value::Object(map)
}

fn rules_from_values(values: &[Value]) -> Vec<PermissionRule> {
    values
        .iter()
        .filter_map(|item| {
            let object = item.as_object()?;
            let action = object.get("action")?.as_str()?;
            let resource = object.get("resource")?.as_str()?;
            let effect = object.get("effect")?.as_str().and_then(Effect::parse)?;
            Some(PermissionRule::new(action, resource, effect))
        })
        .collect()
}

fn allow(action: &str, resource: &str) -> PermissionRule {
    PermissionRule::new(action, resource, Effect::Allow)
}

fn deny(action: &str, resource: &str) -> PermissionRule {
    PermissionRule::new(action, resource, Effect::Deny)
}

fn ask(action: &str, resource: &str) -> PermissionRule {
    PermissionRule::new(action, resource, Effect::Ask)
}

/// Builtin shell-search/read-utility denies for `explore` and `heavy`.
///
/// Reviewed and retained (docs/34 §4.5.2): `explore` has structured
/// `read`/`glob`/`grep`/`code_intel`, and shell search bypasses output
/// truncation/sandbox controls inside a read-only subagent; `heavy` keeps
/// untruncated `read` plus the structured search tools and `shell` for
/// builds/tests/git, so shell search is redundant and encourages context
/// blowup. Piped stream shapers after an allowed command
/// (`cargo test 2>&1 | tail -n 20`, `git log | head -n 20`) remain allowed by
/// the runtime shell effect splitter, and a session permission override can
/// explicitly allow these commands.
fn push_shell_search_denies(rules: &mut Vec<PermissionRule>) {
    for bin in [
        "rg", "grep", "fgrep", "egrep", "find", "fd", "cat", "bat", "head", "tail", "sed", "awk",
        "ls", "tree", "nl",
    ] {
        rules.push(deny("shell", bin));
        rules.push(deny("shell", &format!("{bin} *")));
    }
}

/// Runtime-level alias for a stored or legacy agent id.
///
/// Trims the input and matches it case-insensitively against the pre-rename
/// upstream ids: `build` -> `engineer`, `plan` -> `architect`, `reviewer` ->
/// `review`. Anything else is returned trimmed but otherwise untouched, so a
/// custom agent id is never rewritten.
#[must_use]
pub fn normalize_agent_id(id: &str) -> &str {
    let trimmed = id.trim();
    if trimmed.eq_ignore_ascii_case("build") {
        "engineer"
    } else if trimmed.eq_ignore_ascii_case("plan") {
        "architect"
    } else if trimmed.eq_ignore_ascii_case("reviewer") {
        "review"
    } else if trimmed.eq_ignore_ascii_case("builder") {
        "foreman"
    } else {
        trimmed
    }
}

/// Create or update the agent named by a document entry.
pub(crate) fn resolve<'a>(
    agents: &'a mut Vec<AgentState>,
    id: &str,
    home: &Path,
    document_permissions: &[PermissionRule],
) -> &'a mut AgentState {
    let index = if let Some(index) = agents.iter().position(|agent| agent.id == id) {
        index
    } else {
        let mut agent = AgentState::custom(id);
        agent.push_document_permissions(document_permissions, home);
        agents.push(agent);
        agents.len() - 1
    };
    &mut agents[index]
}
