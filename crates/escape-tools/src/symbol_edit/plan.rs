//! Transactional multi-symbol editing via `ripwire --edit-plan` with a
//! pure-Rust AST-span native atomic planner fallback.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use super::SymbolOp;
use super::file::{FileSnapshot, format_with_bom_eol, read_snapshot};
use super::native::{effective_start_line, splice_symbol_span};
use super::resolve::{
    pick_single_location, resolve_native_target, resolve_unique_candidate_abs,
    split_symbol_and_file,
};
use crate::code_map::{
    RipwireFailure, TempScratchFile, compact_ripwire_cli_output, find_ripwire_binary, relative_to,
    run_ripwire_args, trimmed_stderr,
};
use crate::{ToolContext, ToolError, ToolResult, diff, util};

#[derive(Debug, Clone)]
pub(super) struct PlanEditSpec {
    pub(super) op: SymbolOp,
    pub(super) symbol: String,
    pub(super) path: Option<String>,
    pub(super) content: String,
}

impl PlanEditSpec {
    pub(super) fn from_value(v: &Value) -> Result<Self, ToolError> {
        let raw_op = v
            .get("operation")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new("Each item in `edits` requires `operation`"))?;
        let op = SymbolOp::parse(raw_op)?;
        if !matches!(
            op,
            SymbolOp::Replace | SymbolOp::InsertBefore | SymbolOp::InsertAfter
        ) {
            return Err(ToolError::new(format!(
                "Edit plan item `operation` must be 'replace', 'insert_before', or 'insert_after', got '{raw_op}'"
            )));
        }
        let symbol = v
            .get("symbol")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or_else(|| ToolError::new("Each item in `edits` requires non-empty `symbol`"))?
            .to_string();
        let path = v
            .get("path")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned);
        let content = v
            .get("content")
            .and_then(Value::as_str)
            .ok_or_else(|| ToolError::new("Each item in `edits` requires `content`"))?
            .to_string();
        if op == SymbolOp::Replace && content.trim().is_empty() {
            return Err(ToolError::new(
                "Edit plan item with `operation='replace'` requires non-empty `content`",
            ));
        }
        if matches!(op, SymbolOp::InsertBefore | SymbolOp::InsertAfter) && content.is_empty() {
            return Err(ToolError::new(format!(
                "Edit plan item with `operation='{}'` requires non-empty `content`",
                op.as_str()
            )));
        }
        Ok(Self {
            op,
            symbol,
            path,
            content,
        })
    }
}

pub(super) async fn execute_symbol_edit_plan(
    ctx: &ToolContext,
    root: &Path,
    scope_path: &Path,
    edits: &[PlanEditSpec],
    dry_run: bool,
    post_check: bool,
) -> Result<ToolResult, ToolError> {
    if edits.is_empty() {
        return Err(ToolError::new(
            "Parameter `edits` must contain at least one edit",
        ));
    }

    let mut lock_paths = Vec::with_capacity(edits.len() + 1);
    lock_paths.push(scope_path.to_path_buf());
    for edit in edits {
        let (_, sym_file) = split_symbol_and_file(&edit.symbol, edit.path.as_deref());
        let file_hint = edit.path.as_deref().or(sym_file.as_deref());
        if let Some(p) = file_hint {
            let abs = util::resolve(ctx, p);
            if crate::sandbox::is_protected_secret_path(&abs) {
                return Err(ToolError::new(format!(
                    "Access denied: tool `symbol_edit` may not modify protected credential artifact `{p}`."
                )));
            }
            lock_paths.push(abs);
        }
    }
    let _file_guards = util::lock_files(&lock_paths).await;

    if let Some(res) =
        try_ripwire_edit_plan(ctx, root, scope_path, edits, dry_run, post_check).await?
    {
        return Ok(res);
    }

    let ctx_owned = ctx.clone();
    let root_owned = root.to_path_buf();
    let scope_owned = scope_path.to_path_buf();
    let edits_owned = edits.to_vec();
    tokio::task::spawn_blocking(move || {
        execute_native_edit_plan(&ctx_owned, &root_owned, &scope_owned, &edits_owned, dry_run)
    })
    .await
    .map_err(|e| ToolError::new(format!("Symbol edit plan task failed: {e}")))?
}

async fn try_ripwire_edit_plan(
    ctx: &ToolContext,
    root: &Path,
    scope_path: &Path,
    edits: &[PlanEditSpec],
    dry_run: bool,
    post_check: bool,
) -> Result<Option<ToolResult>, ToolError> {
    let Some(binary) = find_ripwire_binary() else {
        return Ok(None);
    };

    let mut before_snaps: BTreeMap<PathBuf, FileSnapshot> = BTreeMap::new();
    let mut plan_entries = Vec::with_capacity(edits.len());
    for edit in edits {
        let local_scope = edit
            .path
            .as_deref()
            .map_or_else(|| scope_path.to_path_buf(), |p| util::resolve(ctx, p));
        let (mcp_sym, mcp_file) = split_symbol_and_file(&edit.symbol, edit.path.as_deref());
        if let Some(abs) = resolve_unique_candidate_abs(
            ctx,
            root,
            &local_scope,
            &edit.symbol,
            edit.path.as_deref(),
        ) && !before_snaps.contains_key(&abs)
            && let Ok(snap) = read_snapshot(&ctx.directory, &abs)
        {
            before_snaps.insert(abs, snap);
        }
        let mut obj = json!({
            "op": edit.op.mcp_tool(),
            "target": mcp_sym,
            "payload": edit.content,
        });
        if let Some(f) = mcp_file {
            obj["file"] = json!(f);
        }
        plan_entries.push(obj);
    }

    let plan_doc = json!({
        "version": 1,
        "edits": plan_entries,
    });
    let serialized = serde_json::to_vec_pretty(&plan_doc)
        .map_err(|e| ToolError::new(format!("Failed to serialize edit plan: {e}")))?;
    let tmp = TempScratchFile::write_new("oc-edit-plan", ".json", &serialized)?;

    let mut args = vec![
        OsString::from(root.as_os_str()),
        OsString::from(format!("--edit-plan={}", tmp.path().display())),
        OsString::from(if dry_run { "--dry-run" } else { "--apply" }),
    ];
    if !post_check {
        args.push(OsString::from("--no-post-check"));
    }

    let cancel = ctx.cancel.clone().unwrap_or_default();
    let res = tokio::select! {
        () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
        out = run_ripwire_args(&binary, &args) => out,
    };

    match res {
        Ok(run) => Ok(Some(build_ripwire_plan_result(
            ctx,
            &before_snaps,
            edits.len(),
            dry_run,
            &run.stdout,
            &run.stderr,
        ))),
        Err(RipwireFailure::Timeout { timeout }) => Err(ToolError::new(format!(
            "ripwire edit-plan timed out after {} ms",
            timeout.as_millis()
        ))),
        Err(RipwireFailure::Spawn { .. }) => Ok(None),
        Err(RipwireFailure::Exit { code, stderr }) => {
            let err_text = String::from_utf8_lossy(&stderr);
            let lower = err_text.to_ascii_lowercase();
            let unsupported_flag = lower.contains("unrecognized")
                || lower.contains("unknown option")
                || lower.contains("unexpected argument");
            if unsupported_flag {
                Ok(None)
            } else {
                Err(ToolError::new(format!(
                    "ripwire edit-plan failed (status {}): {}",
                    code.map_or_else(|| "signal".to_owned(), |c| c.to_string()),
                    err_text.trim()
                )))
            }
        }
    }
}

fn build_ripwire_plan_result(
    ctx: &ToolContext,
    before_snaps: &BTreeMap<PathBuf, FileSnapshot>,
    edit_count: usize,
    dry_run: bool,
    stdout: &str,
    stderr: &[u8],
) -> ToolResult {
    let stdout_clean = compact_ripwire_cli_output(stdout);
    let mut file_diffs = Vec::new();
    if !dry_run {
        for (abs, before) in before_snaps {
            if let Ok(after) = read_snapshot(&ctx.directory, abs)
                && after.clean_lf != before.clean_lf
            {
                file_diffs.push(diff::file_diff(
                    &before.display_rel,
                    &before.clean_lf,
                    &after.clean_lf,
                    "updated",
                ));
            }
        }
    }
    let mut summary = format!(
        "{} edit plan ({} step{}) via ripwire.",
        if dry_run {
            "Dry-run validated"
        } else {
            "Applied"
        },
        edit_count,
        if edit_count == 1 { "" } else { "s" }
    );
    if !stdout_clean.trim().is_empty() {
        let _ = write!(summary, "\n{stdout_clean}");
    }
    let mut meta = json!({
        "operation": "plan",
        "engine": "ripwire",
        "dry_run": dry_run,
        "edit_count": edit_count,
        "files": file_diffs,
    });
    if let Some(err) = trimmed_stderr(stderr) {
        meta["ripwire_stderr"] = json!(err);
    }
    ToolResult::text(summary).with_metadata(meta)
}

struct ResolvedPlanStep {
    op: SymbolOp,
    symbol: String,
    start_line: usize,
    end_line: usize,
    content_lf: String,
}

#[expect(
    clippy::too_many_lines,
    reason = "Cohesive atomic stage-and-rollback edit plan."
)]
pub(super) fn execute_native_edit_plan(
    ctx: &ToolContext,
    root: &Path,
    scope_path: &Path,
    edits: &[PlanEditSpec],
    dry_run: bool,
) -> Result<ToolResult, ToolError> {
    let mut grouped: BTreeMap<PathBuf, Vec<ResolvedPlanStep>> = BTreeMap::new();
    for edit in edits {
        let local_scope = edit
            .path
            .as_deref()
            .map_or_else(|| scope_path.to_path_buf(), |p| util::resolve(ctx, p));
        let locs =
            resolve_native_target(ctx, root, &local_scope, &edit.symbol, edit.path.as_deref())?;
        let target = pick_single_location(ctx, &locs, &edit.symbol)?;
        let content_lf = edit.content.replace("\r\n", "\n");
        let start_line = effective_start_line(target, edit.op, &content_lf);
        grouped
            .entry(target.abs_path.clone())
            .or_default()
            .push(ResolvedPlanStep {
                op: edit.op,
                symbol: target.name.clone(),
                start_line,
                end_line: target.end_line,
                content_lf,
            });
    }

    let mut staged: Vec<(PathBuf, FileSnapshot, String, usize)> = Vec::new();
    for (abs_path, mut steps) in grouped {
        steps.sort_by(|a, b| {
            b.start_line
                .cmp(&a.start_line)
                .then(b.end_line.cmp(&a.end_line))
        });
        // Reject overlapping spans against the same file before modifying anything.
        let mut seen_ranges: Vec<(usize, usize, &str)> = Vec::new();
        for step in &steps {
            for &(prev_s, prev_e, prev_sym) in &seen_ranges {
                let overlaps = step.start_line <= prev_e && prev_s <= step.end_line;
                if overlaps {
                    return Err(ToolError::new(format!(
                        "Overlapping edit plan targets `{}` ({}-{}) and `{}` ({}-{}) in {}",
                        step.symbol,
                        step.start_line,
                        step.end_line,
                        prev_sym,
                        prev_s,
                        prev_e,
                        abs_path.display()
                    )));
                }
            }
            seen_ranges.push((step.start_line, step.end_line, &step.symbol));
        }

        let snap = read_snapshot(&ctx.directory, &abs_path)?;
        let mut current_lf = snap.clean_lf.clone();
        let step_count = steps.len();
        for step in steps {
            current_lf = splice_symbol_span(
                &current_lf,
                step.start_line,
                step.end_line,
                step.op,
                &step.content_lf,
            )?;
        }
        staged.push((abs_path, snap, current_lf, step_count));
    }

    let mut diffs = Vec::new();
    let mut touched = BTreeSet::new();
    let mut written_backups: Vec<(&PathBuf, String)> = Vec::new();
    for (abs_path, snap, after_lf, _) in &staged {
        if *after_lf == snap.clean_lf {
            continue;
        }
        if !dry_run {
            let orig_encoded = format_with_bom_eol(&snap.clean_lf, snap.bom, snap.crlf);
            let encoded = format_with_bom_eol(after_lf, snap.bom, snap.crlf);
            if let Err(err) = util::atomic_write(abs_path, encoded.as_bytes()) {
                for (prev_path, prev_bytes) in written_backups.into_iter().rev() {
                    let _ = util::atomic_write(prev_path, prev_bytes.as_bytes());
                }
                return Err(ToolError::new(format!(
                    "Failed to write {}: {err}",
                    snap.display_rel
                )));
            }
            written_backups.push((abs_path, orig_encoded));
        }
        touched.insert(relative_to(root, abs_path));
        diffs.push(diff::file_diff(
            &snap.display_rel,
            &snap.clean_lf,
            after_lf,
            if dry_run { "planned" } else { "updated" },
        ));
    }

    let mode_label = if dry_run {
        "Dry-run validated"
    } else {
        "Applied"
    };
    let summary = format!(
        "{mode_label} atomic edit plan ({} edit{} across {} file{}, native AST planner).",
        edits.len(),
        if edits.len() == 1 { "" } else { "s" },
        touched.len(),
        if touched.len() == 1 { "" } else { "s" }
    );
    Ok(ToolResult::text(summary).with_metadata(json!({
        "operation": "plan",
        "engine": "native",
        "dry_run": dry_run,
        "edit_count": edits.len(),
        "touched_files": touched.into_iter().collect::<Vec<_>>(),
        "files": diffs,
    })))
}
