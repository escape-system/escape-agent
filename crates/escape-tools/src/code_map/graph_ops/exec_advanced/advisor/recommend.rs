use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;

use serde_json::json;

use super::super::super::super::CodeMapTool;
use super::super::super::super::native_index::tree_root_for;
use super::super::super::super::ripwire::{RipwireFailure, find_ripwire_binary, run_ripwire_args};
use super::xml::{extract_tag_body, extract_xml_attr_local, xml_escape};
use crate::{ToolContext, ToolError, ToolResult};

impl CodeMapTool {
    /// Recommend the best `code_intel` operation(s) for a natural-language task or question.
    pub(in crate::code_map) async fn execute_recommend(
        ctx: &ToolContext,
        target_path: &Path,
        query: &str,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let q = query.trim();

        let mut ripwire_route: Option<(String, Option<String>, Option<String>)> = None;
        let mut ripwire_status = "native_only";

        if let Some(binary) = find_ripwire_binary() {
            let args = vec![
                OsString::from(root.as_os_str()),
                OsString::from(format!("--help-task={q}")),
            ];
            let cancel = ctx.cancel.clone().unwrap_or_default();
            let res = tokio::select! {
                () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
                out = run_ripwire_args(&binary, &args) => out,
            };
            if let Ok(out) = res {
                let raw = out.stdout.trim().to_owned();
                if raw.contains("status=\"recommend\"") {
                    ripwire_status = "recommend";
                    let intent = extract_xml_attr_local(&raw, "intent");
                    let run_cmd = extract_tag_body(&raw, "run");
                    ripwire_route = Some((raw, intent, run_cmd));
                } else if raw.contains("status=\"abstain\"") {
                    ripwire_status = "abstain";
                }
            } else if let Err(RipwireFailure::Timeout { timeout }) = res {
                return Err(ToolError::new(format!(
                    "ripwire recommend timed out after {}s",
                    timeout.as_secs()
                )));
            }
        }

        let advice = build_task_recommendations(q, ripwire_route.as_ref());
        let mut out = format!(
            "<recommendation query=\"{}\" ripwire_status=\"{ripwire_status}\">\n",
            xml_escape(q)
        );
        if let Some((_, ref intent, ref run_cmd)) = ripwire_route {
            if let Some(intent) = intent {
                let _ = writeln!(out, "Matched intent: {intent}");
            }
            if let Some(cmd) = run_cmd {
                let _ = writeln!(out, "Underlying engine route: {cmd}");
            }
        }
        out.push_str("\nRecommended `code_intel` calls:\n");
        for (idx, step) in advice.steps.iter().enumerate() {
            let _ = writeln!(out, "{}. {step}", idx + 1);
        }
        let _ = write!(out, "\nTip: {}\n</recommendation>", advice.note);

        Ok(ToolResult::text(out).with_metadata(json!({
            "operation": "recommend",
            "engine": if ripwire_route.is_some() { "ripwire+advisor" } else { "advisor" },
            "ripwire_status": ripwire_status,
            "suggested_operations": advice.operations,
        })))
    }
}

struct TaskAdvice {
    operations: Vec<&'static str>,
    steps: Vec<String>,
    note: &'static str,
}

fn build_task_recommendations(
    query: &str,
    ripwire: Option<&(String, Option<String>, Option<String>)>,
) -> TaskAdvice {
    let mut ops = Vec::new();
    let mut steps = Vec::new();
    apply_ripwire_route(query, ripwire, &mut ops, &mut steps);
    apply_keyword_routes(query, &mut ops, &mut steps);
    if steps.is_empty() {
        apply_default_routes(query, &mut ops, &mut steps);
    }

    TaskAdvice {
        operations: ops,
        steps,
        note: "Combine lookups with operation=\"batch\" (up to 16 `verb:arg` entries), and use operation=\"git\" instead of shell pipelines for read-only git checks.",
    }
}

fn apply_ripwire_route(
    query: &str,
    ripwire: Option<&(String, Option<String>, Option<String>)>,
    ops: &mut Vec<&'static str>,
    steps: &mut Vec<String>,
) {
    let Some((_, _, Some(cmd))) = ripwire else {
        return;
    };
    if cmd.contains("--recall") {
        ops.push("recall");
        steps.push(format!(
            "code_intel(operation=\"recall\", query=\"{query}\") — read relevant design docs & notes."
        ));
    } else if cmd.contains("--rank-by=churn") {
        ops.push("map");
        steps.push("code_intel(operation=\"map\", rank_by=\"churn_decay\") — rank recently modified hotspots.".to_owned());
    } else if cmd.contains("--callers=") || cmd.contains("--uses=") {
        ops.push("references");
        steps.push("code_intel(operation=\"references\", query=\"<Symbol>\") — list direct callers and references.".to_owned());
    } else if cmd.contains("--impact=") {
        ops.push("impact");
        steps.push("code_intel(operation=\"impact\", query=\"<Symbol>\") — compute transitive blast radius.".to_owned());
    } else if cmd.contains("--situ") || cmd.contains("--affected=") || cmd.contains("--test-gate") {
        ops.push("awareness");
        ops.push("verify");
        steps.push("code_intel(operation=\"awareness\") + verify(query=\"test_gate\") — inspect blast radius and test coverage.".to_owned());
    } else if cmd.contains("--from-trace") {
        ops.push("trace");
        steps.push("code_intel(operation=\"trace\", query=\"<stack trace>\") — resolve crash frames to workspace symbols.".to_owned());
    } else if cmd.contains("--for=") {
        ops.push("pack_task");
        steps.push(format!(
            "code_intel(operation=\"pack_task\", query=\"{query}\", adaptive=true) — fetch ranked signatures + bodies."
        ));
    }
}

fn apply_keyword_routes(query: &str, ops: &mut Vec<&'static str>, steps: &mut Vec<String>) {
    let lower = query.to_ascii_lowercase();
    if contains_any(
        &lower,
        &[
            "git", "commit", "status", "diff", "log", "branch", "changed", "history",
        ],
    ) {
        push_unique(ops, "git");
        steps.push("code_intel(operation=\"git\", query=\"status\") or query=\"log:20\" / \"diff\" — safe read-only repo & commit inspection.".to_owned());
    }
    if contains_any(
        &lower,
        &["tree", "overview", "structure", "folder", "files", "module"],
    ) {
        push_unique(ops, "overview");
        steps.push("code_intel(operation=\"overview\", query=\"tree\") or \"report\" — file tree and architecture summary.".to_owned());
    }
    if contains_any(
        &lower,
        &[
            "doc",
            "docs",
            "spec",
            "design",
            "architecture",
            "plan",
            "readme",
            "convention",
        ],
    ) {
        push_unique(ops, "recall");
        steps.push(format!(
            "code_intel(operation=\"recall\", query=\"{query}\") — retrieve full design docs & specs in budget."
        ));
    }
    if contains_any(
        &lower,
        &["delete", "remove", "unused", "dead code", "deprecate"],
    ) {
        push_unique(ops, "safe_delete");
        push_unique(ops, "quality");
        steps.push("code_intel(operation=\"safe_delete\", query=\"<Symbol>\") and quality(query=\"dead_code\") — verify callers & blast radius before removing.".to_owned());
    }
    if contains_any(
        &lower,
        &[
            "impact",
            "caller",
            "reference",
            "who calls",
            "blast",
            "usage",
            "where is",
        ],
    ) {
        push_unique(ops, "impact");
        push_unique(ops, "references");
        steps.push("code_intel(operation=\"impact\", query=\"<Symbol>\") + operation=\"references\" — inspect callers and transitive blast radius.".to_owned());
    }
    if contains_any(
        &lower,
        &[
            "slice", "variable", "taint", "dataflow", "trace", "panic", "stack",
        ],
    ) {
        if lower.contains("panic") || lower.contains("stack") || lower.contains("trace") {
            push_unique(ops, "trace");
            steps.push("code_intel(operation=\"trace\", query=\"<stack trace text>\") — map trace frames to live symbols.".to_owned());
        } else {
            push_unique(ops, "slice");
            steps.push("code_intel(operation=\"slice\", query=\"<fn_name>\", var=\"<var>\", flow=\"both\") — trace variable data flow.".to_owned());
        }
    }
    if contains_any(
        &lower,
        &[
            "parallel",
            "partition",
            "lane",
            "subagent",
            "split",
            "worker",
        ],
    ) {
        push_unique(ops, "plan_lanes");
        push_unique(ops, "pack_task");
        steps.push(format!(
            "code_intel(operation=\"plan_lanes\", query=\"{query}\", partitions=3) — predict file/contract conflicts before spawning workers."
        ));
    }
    if contains_any(
        &lower,
        &["test", "pr", "review", "verify", "quality", "gate", "audit"],
    ) {
        push_unique(ops, "pr_context");
        push_unique(ops, "verify");
        steps.push("code_intel(operation=\"pr_context\") + awareness + verify(query=\"test_gate\") — audit diffs, forgotten tests, and gate coverage.".to_owned());
    }
}

fn apply_default_routes(query: &str, ops: &mut Vec<&'static str>, steps: &mut Vec<String>) {
    push_unique(ops, "pack_task");
    push_unique(ops, "symbol");
    push_unique(ops, "pattern");
    steps.push(format!(
        "code_intel(operation=\"pack_task\", query=\"{query}\", adaptive=true) — start here for ranked signatures, call neighbors, and relevant bodies."
    ));
    steps.push("code_intel(operation=\"symbol\", query=\"<ExactSymbol>\") then expand(query=\"<handle>\", compress=true) to read specific implementations cleanly.".to_owned());
    steps.push("code_intel(operation=\"pattern\", query=\"fn($X, ...)\" | \"grep:needle\") when searching code shapes or literals.".to_owned());
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn push_unique(list: &mut Vec<&'static str>, item: &'static str) {
    if !list.contains(&item) {
        list.push(item);
    }
}
