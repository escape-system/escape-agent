use std::fmt::Write as _;

use serde_json::{Value, json};

use crate::ToolResult;

/// Attach concise contextual AI guidance (`<ai_advice>`) when genuinely helpful,
/// while preserving raw JSON / source-code outputs untouched.
pub(in crate::code_map) fn attach_ai_advice(
    operation: &str,
    query: Option<&str>,
    mut result: ToolResult,
) -> ToolResult {
    let advice = derive_ai_advice(
        operation,
        query,
        result.output.as_deref(),
        result.metadata.as_ref(),
    );
    let Some(advice_text) = advice else {
        return result;
    };

    match &mut result.metadata {
        Some(Value::Object(map)) => {
            map.insert("ai_advice".to_owned(), Value::String(advice_text.clone()));
        }
        None => {
            result.metadata = Some(json!({ "ai_advice": advice_text }));
        }
        _ => {}
    }

    let should_append_text = matches!(
        operation,
        "pack_task" | "git" | "overview" | "pr_context" | "awareness" | "plan_lanes"
    ) || result.output.as_deref().is_some_and(looks_empty_or_miss);

    if should_append_text && let Some(ref mut text) = result.output {
        let trimmed = text.trim_start();
        // Never mutate raw JSON responses (e.g. `quality` JSON modes).
        if !trimmed.starts_with('{') && !trimmed.starts_with('[') && !text.contains("<ai_advice>") {
            if !text.ends_with('\n') {
                text.push('\n');
            }
            let _ = writeln!(text, "<ai_advice>{advice_text}</ai_advice>");
        }
    }

    result
}

fn derive_ai_advice(
    operation: &str,
    query: Option<&str>,
    output: Option<&str>,
    metadata: Option<&Value>,
) -> Option<String> {
    if operation == "recommend" {
        return None;
    }
    let text = output.unwrap_or("");
    if looks_empty_or_miss(text) {
        let q_hint = query.unwrap_or("<task>");
        return Some(format!(
            "Zero matches returned. Try `code_intel(operation=\"pack_task\", query=\"{q_hint}\")` for semantic+graph retrieval, `operation=\"recommend\"` for the best query verb, or `operation=\"pattern\"` (`grep:`/`regex:`)."
        ));
    }
    match operation {
        "git" => {
            let clean = metadata
                .and_then(|m| m.get("clean"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if clean {
                None
            } else {
                Some("Next: use `pr_context` for blast radius across changed files, `affected` for tests to run, or `pack_task` on touched symbols.".to_owned())
            }
        }
        "pack_task" => Some(
            "Next: pass any handle from above to `expand(compress=true)` to inspect bodies, or run `impact`/`references` before modifying shared contracts.".to_owned(),
        ),
        "overview" => Some(
            "Next: run `pack_task(query=...)` for focused context, or `communities` / `map(rank_by=\"authority\"|\"risk\")` to inspect key hubs.".to_owned(),
        ),
        "pr_context" | "awareness" => Some(
            "Next: run `verify(query=\"test_gate\")` and `quality(query=\"delta\")` before concluding changes.".to_owned(),
        ),
        "plan_lanes" => Some(
            "Next: spawn disjoint workers with `subagent` matching the non-overlapping slices above (never assign two writers to the same crate/file)."
                .to_owned(),
        ),
        _ => None,
    }
}

fn looks_empty_or_miss(text: &str) -> bool {
    let t = text.trim();
    t.is_empty()
        || t.contains("No pattern matches")
        || t.contains("No matching Markdown")
        || t.contains("No symbols found")
        || t.contains("0 matches found")
        || t.contains("Found 0 matches")
        || t.starts_with("0 matches")
}
