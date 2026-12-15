//! Built-in agents and application of document-level agent configuration.
//!
//! Permissions compose as `built-in defaults ++ document permissions ++
//! per-agent permissions`, so a later, more specific rule wins (docs/14).

mod prompts;

use std::path::Path;

use serde_json::{Map, Value};

use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::markdown_agents::MarkdownAgent;
use crate::permissions::{Effect, PermissionRule, default_rules, expand_home};

use prompts::{
    PROMPT_ARCHITECT, PROMPT_DOCS, PROMPT_ENGINEER, PROMPT_EXPLORE, PROMPT_FOREMAN, PROMPT_HEAVY,
    PROMPT_ORGANIZER, PROMPT_REVIEW, PROMPT_SUMMARY, PROMPT_TITLE, PROMPT_UI,
};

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

/// The thirteen built-in agents in their canonical order.
///
/// `engineer`, `architect`, `review`, `general`, `explore`, `ui`, `docs`,
/// `organizer`, `foreman`, `heavy`, then the hidden system agents `compaction`,
/// `title`, `summary`.
#[must_use]
pub(crate) fn builtins(home: &Path) -> Vec<AgentState> {
    let _ = home;

    let mut engineer = AgentState::new("engineer", "Engineer", "primary");
    engineer.description = Some(
        "The default implementation agent. Plans, implements, tests, and verifies changes across the workspace.".to_owned(),
    );
    engineer.system = Some(PROMPT_ENGINEER.to_owned());
    engineer.permissions.push(allow("question", "*"));

    let mut architect = AgentState::new("architect", "Architect", "primary");
    architect.description = Some(
        "Docs-first design agent. Writes plans and design notes under docs/ and does not edit code.".to_owned(),
    );
    architect.system = Some(PROMPT_ARCHITECT.to_owned());
    architect.permissions.push(allow("question", "*"));
    architect.permissions.push(deny("edit", "*"));
    architect.permissions.push(deny("write", "*"));
    architect.permissions.push(deny("patch", "*"));
    architect.permissions.push(allow("edit", "docs/**"));
    architect.permissions.push(allow("write", "docs/**"));
    architect.permissions.push(allow("patch", "docs/**"));

    let mut review = AgentState::new("review", "Review", "primary");
    review.description = Some(
        "Read-only review agent. Inspects diffs, runs verification gates, and checks invariants without editing files.".to_owned(),
    );
    review.system = Some(PROMPT_REVIEW.to_owned());
    review.permissions.push(allow("question", "*"));
    review.permissions.push(deny("edit", "*"));
    review.permissions.push(deny("write", "*"));
    review.permissions.push(deny("patch", "*"));

    let mut general = AgentState::new("general", "General", "subagent");
    general.description = Some(
        "General-purpose agent for researching complex questions and executing multi-step tasks. Use this agent to execute multiple units of work in parallel.".to_owned(),
    );
    general.permissions.push(deny("question", "*"));

    let mut explore = AgentState::new("explore", "Explore", "subagent");
    explore.description = Some(
        "Fast agent specialized for exploring codebases. Use this when you need to quickly find files by patterns, search code for keywords, or answer questions about the codebase.".to_owned(),
    );
    explore.system = Some(PROMPT_EXPLORE.to_owned());
    explore.permissions.push(deny("*", "*"));
    explore.permissions.push(allow("shell", "*"));
    push_shell_search_denies(&mut explore.permissions);
    explore.permissions.push(allow("grep", "*"));
    explore.permissions.push(allow("glob", "*"));
    explore.permissions.push(allow("webfetch", "*"));
    explore.permissions.push(allow("websearch", "*"));
    explore.permissions.push(allow("read", "*"));
    explore.permissions.push(allow("code_map", "*"));
    explore.permissions.push(allow("key_health", "*"));
    explore.permissions.push(allow("box:read", "*"));
    explore.permissions.push(allow("skill", "*"));
    explore.permissions.push(ask("read", "*.env"));
    explore.permissions.push(ask("read", "*.env.*"));
    explore.permissions.push(allow("read", "*.env.example"));
    explore.permissions.push(deny("subagent", "*"));
    explore.permissions.push(allow("external_directory", "*"));

    let mut ui = AgentState::new("ui", "UI", "subagent");
    ui.description = Some(
        "Frontend UI agent. Owns ui/** and web/**, keeping pickers and live views synchronized with server state."
            .to_owned(),
    );
    ui.system = Some(PROMPT_UI.to_owned());
    ui.permissions.push(allow("question", "*"));
    ui.permissions.push(deny("edit", "*"));
    ui.permissions.push(deny("write", "*"));
    ui.permissions.push(deny("patch", "*"));
    for resource in ["ui/**", "web/**"] {
        ui.permissions.push(allow("edit", resource));
        ui.permissions.push(allow("write", resource));
        ui.permissions.push(allow("patch", resource));
    }

    let mut docs = AgentState::new("docs", "Docs", "subagent");
    docs.description = Some(
        "Documentation owner. Writes docs/**, README.md and AGENTS.md and never edits code."
            .to_owned(),
    );
    docs.system = Some(PROMPT_DOCS.to_owned());
    docs.permissions.push(allow("question", "*"));
    docs.permissions.push(deny("edit", "*"));
    docs.permissions.push(deny("write", "*"));
    docs.permissions.push(deny("patch", "*"));
    for resource in ["docs/**", "README.md", "AGENTS.md"] {
        docs.permissions.push(allow("edit", resource));
        docs.permissions.push(allow("write", resource));
        docs.permissions.push(allow("patch", resource));
    }

    let mut organizer = AgentState::new("organizer", "Organizer", "subagent");
    organizer.description = Some(
        "Persistent peer broker (`role: coordinator`). Sits beside the main session (`peerID`), inspects `key_health(include_models=true)`, spawns worker and `foreman` subagents directly onto the main session while handling completions/retries/`roster`, and reports one synthesis back."
            .to_owned(),
    );
    organizer.system = Some(PROMPT_ORGANIZER.to_owned());
    for action in ["question", "edit", "write", "patch", "shell", "bash"] {
        organizer.permissions.push(deny(action, "*"));
    }

    let mut foreman = AgentState::new("foreman", "Foreman", "subagent");
    foreman.description = Some(
        "Persistent LLM conveyor-belt supervisor (`role: coordinator`). Manages the `job` belt (status/queue/schedule/hold/release/merge/split/order/cancel/restart), serializes verification gates without modifying source files, and notifies requesters on completion."
            .to_owned(),
    );
    foreman.system = Some(PROMPT_FOREMAN.to_owned());
    foreman.steps = Some(120);
    for action in ["question", "edit", "write", "patch"] {
        foreman.permissions.push(deny(action, "*"));
    }
    foreman.permissions.push(allow("external_directory", "*"));

    let mut heavy = AgentState::new("heavy", "Heavy", "subagent");
    heavy.description = Some(
        "Deep whole-file worker specialist (`whole: true` reads by default, 120-step budget). Dispatched by `organizer` (or for focused single-scope deep analysis/edits); not a substitute for `organizer` on multi-worker tasks."
            .to_owned(),
    );
    heavy.system = Some(PROMPT_HEAVY.to_owned());
    heavy.steps = Some(120);
    heavy.permissions.push(deny("question", "*"));
    heavy.permissions.push(allow("external_directory", "*"));
    push_shell_search_denies(&mut heavy.permissions);

    let mut compaction = AgentState::new("compaction", "Compaction", "primary");
    compaction.hidden = true;
    compaction.permissions.push(deny("*", "*"));

    let mut title = AgentState::new("title", "Title", "primary");
    title.hidden = true;
    title.system = Some(PROMPT_TITLE.to_owned());
    title.permissions.push(deny("*", "*"));

    let mut summary = AgentState::new("summary", "Summary", "primary");
    summary.hidden = true;
    summary.system = Some(PROMPT_SUMMARY.to_owned());
    summary.permissions.push(deny("*", "*"));

    vec![
        engineer, architect, review, general, explore, ui, docs, organizer, foreman, heavy,
        compaction, title, summary,
    ]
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

/// Apply markdown-defined agents after every JSON document.
pub(crate) fn apply_markdown(
    agents: &mut Vec<AgentState>,
    entries: &[MarkdownAgent],
    home: &Path,
    document_permissions: &[PermissionRule],
    diagnostics: &mut Vec<Diagnostic>,
) {
    for entry in entries {
        if entry
            .frontmatter
            .get("disabled")
            .and_then(crate::markdown::coerce_bool)
            == Some(true)
        {
            agents.retain(|agent| agent.id != entry.id);
            continue;
        }
        let existed = agents.iter().any(|agent| agent.id == entry.id);
        let source = entry.path.to_string_lossy().into_owned();
        let state = resolve(agents, &entry.id, home, document_permissions);
        if entry.frontmatter_invalid {
            state.permissions = vec![deny("*", "*")];
        }
        if !existed {
            "all".clone_into(&mut state.mode);
        }

        let mut item = Map::new();
        item.insert("system".to_owned(), Value::String(entry.body.clone()));
        if let Some(value) = entry.frontmatter.get("description").and_then(Value::as_str) {
            item.insert("description".to_owned(), Value::String(value.to_owned()));
        }
        if let Some(value) = entry.frontmatter.get("color").and_then(Value::as_str) {
            item.insert("color".to_owned(), Value::String(value.to_owned()));
        }
        if let Some(value) = entry
            .frontmatter
            .get("hidden")
            .and_then(crate::markdown::coerce_bool)
        {
            item.insert("hidden".to_owned(), Value::Bool(value));
        }
        if let Some(value) = entry.frontmatter.get("steps").and_then(Value::as_u64) {
            item.insert("steps".to_owned(), Value::from(value));
        }
        if let Some(mode) = entry.forced_mode.clone().or_else(|| {
            entry
                .frontmatter
                .get("mode")
                .and_then(Value::as_str)
                .map(str::to_owned)
        }) {
            item.insert("mode".to_owned(), Value::String(mode));
        }
        if let Some(value) = entry.frontmatter.get("model") {
            match crate::normalize::model_selection(value) {
                Some(selection) => {
                    item.insert("model".to_owned(), selection);
                }
                None => diagnostics.push(Diagnostic::new(
                    Some(&source),
                    DiagnosticKind::Invalid,
                    "$.model",
                    "invalid model reference in agent frontmatter; ignored",
                )),
            }
        }
        let mut body = Map::new();
        for key in ["temperature", "top_p"] {
            if let Some(value) = entry.frontmatter.get(key).filter(|value| value.is_number()) {
                body.insert(key.to_owned(), value.clone());
            }
        }
        if !body.is_empty() {
            item.insert(
                "request".to_owned(),
                serde_json::json!({ "body": Value::Object(body) }),
            );
        }
        state.apply(&item, home);
    }
}
