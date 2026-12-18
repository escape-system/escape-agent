//! Application of markdown-defined agents over JSON configuration.

use std::path::Path;

use serde_json::{Map, Value};

use crate::diagnostic::{Diagnostic, DiagnosticKind};
use crate::markdown_agents::MarkdownAgent;
use crate::permissions::PermissionRule;

use super::{AgentState, deny, resolve};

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
