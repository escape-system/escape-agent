//! AI advisor (`recommend`), read-only `git` inspection, and contextual next-step hints
//! for `code_intel`.

use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::process::Command;

use super::super::super::CodeMapTool;
use super::super::super::native_index::{relative_scope, tree_root_for};
use super::super::super::ripwire::{
    RipwireFailure, find_ripwire_binary, run_ripwire_args, trimmed_stderr,
};
use super::super::exec_batch::truncate_budget;
use crate::{ToolContext, ToolError, ToolResult};

const GIT_TIMEOUT_SECS: u64 = 15;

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

    /// Safe read-only `git` inspection (`status`, `log`, `diff`, `show`, `branch`) without shell pipes.
    pub(in crate::code_map) async fn execute_git(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        max_tokens: usize,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let scope = relative_scope(&root, target_path);
        let parsed = parse_git_query(query.unwrap_or("status"), limit, scope.as_deref())?;

        let mut cmd = Command::new("git");
        crate::code_map::files::harden_git_tokio_command(&mut cmd);
        cmd.arg("--no-pager")
            .arg("-C")
            .arg(&root)
            .args(&parsed.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let cancel = ctx.cancel.clone().unwrap_or_default();
        let output = tokio::select! {
            () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
            res = tokio::time::timeout(Duration::from_secs(GIT_TIMEOUT_SECS), cmd.output()) => {
                match res {
                    Ok(Ok(out)) => out,
                    Ok(Err(err)) => {
                        return Err(ToolError::new(format!("Failed to execute git: {err}")));
                    }
                    Err(_) => {
                        return Err(ToolError::new(format!(
                            "git {} timed out after {GIT_TIMEOUT_SECS}s",
                            parsed.subcommand
                        )));
                    }
                }
            }
        };

        if !output.status.success() {
            let stderr = trimmed_stderr(&output.stderr).unwrap_or_else(|| "git failed".to_owned());
            return Err(ToolError::new(format!(
                "code_intel(operation=\"git\", query=\"{}\") failed: {stderr}",
                query.unwrap_or("status").trim()
            )));
        }

        let max_chars = max_tokens.saturating_mul(4).max(800);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let trimmed = stdout.trim();
        let body = if trimmed.is_empty() {
            format!("(clean / no output for git {})", parsed.subcommand)
        } else {
            truncate_budget(trimmed, max_chars)
        };
        let header = format!(
            "<git subcommand=\"{}\" root=\"{}\">\n{body}\n</git>",
            parsed.subcommand,
            xml_escape(&root.display().to_string()),
        );
        Ok(ToolResult::text(header).with_metadata(json!({
            "operation": "git",
            "subcommand": parsed.subcommand,
            "engine": "git",
            "clean": trimmed.is_empty(),
        })))
    }
}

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

struct ParsedGit {
    subcommand: &'static str,
    args: Vec<String>,
}

fn parse_git_query(raw: &str, limit: usize, scope: Option<&str>) -> Result<ParsedGit, ToolError> {
    let trimmed = raw.trim();
    let trimmed = if trimmed.is_empty() {
        "status"
    } else {
        trimmed
    };
    let trimmed = trimmed.strip_prefix("git ").unwrap_or(trimmed).trim();

    if trimmed.contains('\0')
        || trimmed.contains(';')
        || trimmed.contains('&')
        || trimmed.contains('|')
        || trimmed.contains('`')
        || trimmed.contains("$(")
    {
        return Err(ToolError::new(
            "Unsupported characters in `git` query; pass a simple mode like 'status', 'log', 'log:20', 'diff', 'diff:main', 'show:HEAD', or 'branch'.",
        ));
    }

    let (verb, rest) = if let Some((left, right)) = trimmed.split_once(':') {
        (left.trim(), Some(right.trim()))
    } else if let Some((left, right)) = trimmed.split_once(char::is_whitespace) {
        (left.trim(), Some(right.trim()))
    } else {
        (trimmed, None)
    };

    let (rest_ref, pathspecs) = split_rev_and_pathspecs(rest)?;

    let (subcommand, mut args): (&'static str, Vec<String>) = match verb {
        "status" => (
            "status",
            vec![
                "status".to_owned(),
                "--short".to_owned(),
                "--branch".to_owned(),
            ],
        ),
        "log" => {
            let count = parse_log_count(rest_ref.as_deref(), limit);
            (
                "log",
                vec![
                    "log".to_owned(),
                    "--oneline".to_owned(),
                    "--decorate".to_owned(),
                    "-n".to_owned(),
                    count.to_string(),
                ],
            )
        }
        "diff" => {
            let mut v = vec!["diff".to_owned(), "--stat".to_owned()];
            if let Some(rev) = rest_ref.as_deref().filter(|s| !s.is_empty()) {
                if rev == "--patch" || rev == "patch" {
                    v = vec!["diff".to_owned()];
                } else {
                    push_rev_tokens(&mut v, rev)?;
                }
            }
            ("diff", v)
        }
        "show" => {
            // `rest_ref` may carry several whitespace-separated tokens (for example
            // `5a7fefdc --stat`); each one is validated and passed as its own argv entry.
            let mut v = vec!["show".to_owned(), "--stat".to_owned()];
            if let Some(rev) = rest_ref.as_deref().filter(|s| !s.is_empty()) {
                push_rev_tokens(&mut v, rev)?;
            }
            if !v.iter().skip(1).any(|a| !a.starts_with('-')) {
                v.push("HEAD".to_owned());
            }
            ("show", v)
        }
        "branch" => ("branch", vec!["branch".to_owned(), "-vv".to_owned()]),
        other => {
            return Err(ToolError::new(format!(
                "Unsupported read-only git query '{other}'. Expected 'status', 'log' (or 'log:20'), 'diff' (or 'diff:<ref>' / 'diff:patch' / 'diff -- <path>'), 'show:<rev>', or 'branch'."
            )));
        }
    };

    if !pathspecs.is_empty() {
        args.push("--".to_owned());
        args.extend(pathspecs);
    } else if let Some(rel) = scope.filter(|s| !s.is_empty()) {
        args.push("--".to_owned());
        args.push(rel.to_owned());
    }

    Ok(ParsedGit { subcommand, args })
}

fn split_rev_and_pathspecs(rest: Option<&str>) -> Result<(Option<String>, Vec<String>), ToolError> {
    let Some(raw) = rest.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, Vec::new()));
    };
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let Some(sep_idx) = tokens.iter().position(|tok| *tok == "--") else {
        return Ok((Some(raw.to_owned()), Vec::new()));
    };
    let rev = if sep_idx == 0 {
        None
    } else {
        Some(tokens[..sep_idx].join(" "))
    };
    let mut pathspecs = Vec::new();
    for path in &tokens[sep_idx + 1..] {
        validate_git_pathspec(path)?;
        pathspecs.push((*path).to_owned());
    }
    Ok((rev, pathspecs))
}

fn validate_git_pathspec(value: &str) -> Result<(), ToolError> {
    if value.is_empty() || value.starts_with('-') {
        return Err(ToolError::new(format!(
            "Unsupported git option '{value}' in read-only git inspection."
        )));
    }
    Ok(())
}

fn parse_log_count(rest: Option<&str>, default_limit: usize) -> usize {
    let default = default_limit.clamp(1, 200);
    let Some(raw) = rest.filter(|s| !s.is_empty()) else {
        return default;
    };
    let stripped = raw.trim().strip_prefix("-n").map_or(raw.trim(), str::trim);
    stripped
        .strip_prefix('-')
        .unwrap_or(stripped)
        .parse::<usize>()
        .map_or(default, |n| n.clamp(1, 200))
}

/// Output-shaping flags that are safe to forward to read-only `git diff` / `git show`.
const SAFE_GIT_FLAGS: &[&str] = &[
    "--stat",
    "--patch",
    "--name-only",
    "--name-status",
    "--shortstat",
];

/// Append whitespace-separated revisions and safe output flags to `args`.
fn push_rev_tokens(args: &mut Vec<String>, tokens: &str) -> Result<(), ToolError> {
    for tok in tokens.split_whitespace() {
        validate_git_ref(tok)?;
        match tok {
            "--stat" => {
                if !args.iter().any(|a| a == "--stat") {
                    args.push(tok.to_owned());
                }
            }
            "--patch" => args.retain(|a| a != "--stat"),
            "--name-only" | "--name-status" | "--shortstat" => {
                args.retain(|a| a != "--stat");
                if !args.iter().any(|a| a == tok) {
                    args.push(tok.to_owned());
                }
            }
            other => args.push(other.to_owned()),
        }
    }
    Ok(())
}

fn validate_git_ref(value: &str) -> Result<(), ToolError> {
    if value.starts_with('-') && !SAFE_GIT_FLAGS.contains(&value) {
        return Err(ToolError::new(format!(
            "Unsupported git option '{value}' in read-only git inspection."
        )));
    }
    Ok(())
}

fn contains_any(haystack: &str, needles: &[&str]) -> bool {
    needles.iter().any(|n| haystack.contains(n))
}

fn push_unique(list: &mut Vec<&'static str>, item: &'static str) {
    if !list.contains(&item) {
        list.push(item);
    }
}

fn extract_xml_attr_local(xml: &str, attr: &str) -> Option<String> {
    let pat = format!("{attr}=\"");
    let start = xml.find(&pat)? + pat.len();
    let end = xml[start..].find('"')?;
    Some(xml[start..start + end].to_owned())
}

fn extract_tag_body(xml: &str, tag: &str) -> Option<String> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = xml.find(&open)? + open.len();
    let end = xml[start..].find(&close)?;
    let raw = xml[start..start + end].trim();
    Some(
        raw.replace("&apos;", "'")
            .replace("&quot;", "\"")
            .replace("&amp;", "&")
            .replace("&lt;", "<")
            .replace("&gt;", ">"),
    )
}

fn xml_escape(input: &str) -> String {
    input
        .replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

#[cfg(test)]
mod tests {
    use super::parse_git_query;

    #[test]
    fn show_splits_revision_and_safe_flags_into_separate_arguments() {
        for raw in ["show:5a7fefdc --stat", "show 5a7fefdc --stat"] {
            let parsed = parse_git_query(raw, 50, None).expect(raw);
            assert_eq!(parsed.subcommand, "show");
            assert_eq!(parsed.args, vec!["show", "--stat", "5a7fefdc"], "{raw}");
        }
        let patch = parse_git_query("show:HEAD~1 --patch", 50, None).expect("patch");
        assert_eq!(patch.args, vec!["show", "HEAD~1"]);
        let names = parse_git_query("show:abc123 --name-only", 50, None).expect("names");
        assert_eq!(names.args, vec!["show", "abc123", "--name-only"]);
        let default_head = parse_git_query("show", 50, None).expect("head");
        assert_eq!(default_head.args, vec!["show", "--stat", "HEAD"]);
        let flag_only = parse_git_query("show --stat", 50, None).expect("flag only");
        assert_eq!(flag_only.args, vec!["show", "--stat", "HEAD"]);
        let diff = parse_git_query("diff:main --stat", 50, None).expect("diff stat");
        assert_eq!(diff.args, vec!["diff", "--stat", "main"]);
    }

    #[test]
    fn parse_git_query_accepts_dash_dash_pathspecs_and_blocks_unsafe_flags() {
        let diff_paths = parse_git_query("diff -- frontend/a.jsx frontend/b.jsx", 50, None)
            .expect("diff -- <paths>");
        assert_eq!(diff_paths.subcommand, "diff");
        assert_eq!(
            diff_paths.args,
            vec!["diff", "--stat", "--", "frontend/a.jsx", "frontend/b.jsx"]
        );

        let rev_and_path =
            parse_git_query("diff main -- frontend/a.jsx", 50, None).expect("diff <rev> -- <path>");
        assert_eq!(
            rev_and_path.args,
            vec!["diff", "--stat", "main", "--", "frontend/a.jsx"]
        );

        let patch_and_path = parse_git_query("diff --patch -- frontend/a.jsx", 50, None)
            .expect("diff --patch -- <path>");
        assert_eq!(patch_and_path.args, vec!["diff", "--", "frontend/a.jsx"]);

        let log_path = parse_git_query("log -n 5 -- docs", 50, None).expect("log -n 5 -- docs");
        assert_eq!(
            log_path.args,
            vec!["log", "--oneline", "--decorate", "-n", "5", "--", "docs"]
        );

        assert!(parse_git_query("diff --ext-diff -- frontend/a.jsx", 50, None).is_err());
        assert!(parse_git_query("show:HEAD --ext-diff", 50, None).is_err());
        assert!(parse_git_query("diff -- --exec=evil", 50, None).is_err());
    }
}
