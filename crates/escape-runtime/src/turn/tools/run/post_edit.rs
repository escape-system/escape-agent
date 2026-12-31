use std::path::Path;

use escape_types::message::ToolContent;
use serde_json::{Map, Value};

use crate::runtime::Runtime;

#[allow(clippy::too_many_arguments)]
pub(in crate::turn) async fn maybe_attach_post_edit_intelligence(
    runtime: &Runtime,
    directory: &str,
    tool_name: &str,
    input: &Map<String, Value>,
    parts: &mut Vec<ToolContent>,
    metadata: &mut Option<Map<String, Value>>,
    session_id: &str,
    tool_call_id: Option<&str>,
) {
    let root = Path::new(directory);
    let changed = collect_mutated_code_files(root, tool_name, input, metadata.as_ref());
    if changed.is_empty() {
        return;
    }
    runtime.record_session_mutation(session_id, &changed).await;
    let groups = crate::turn::verify::group_changed_files(root, &changed);
    if let Some(call_id) = tool_call_id {
        for group in &groups {
            crate::mission::record_mutation_group(
                runtime,
                session_id,
                directory,
                tool_name,
                Some(call_id),
                &group.repo_root,
                &group.files,
            )
            .await;
        }
    } else {
        crate::turn::verify::record_mutation_groups(
            runtime, session_id, directory, tool_name, &groups,
        )
        .await;
    }

    let mut progress_meta = Map::new();
    progress_meta.insert(
        "phase".to_owned(),
        Value::String("post_edit_intelligence".to_owned()),
    );
    crate::turn::report_tool_progress(progress_meta);

    let hook = runtime.edit_diagnostics();
    let lsp_fut = async {
        match hook {
            Some(h) => Some(h.after_edit(root, &changed).await),
            None => None,
        }
    };
    let radar_fut = collect_scoped_radar(root, &changed, &groups);
    let (lsp_diag, radar) = tokio::join!(lsp_fut, radar_fut);

    if let Some(diag) = lsp_diag {
        if let Some(text) = diag
            .formatted
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            append_tool_supplement(parts, text);
        }
        if let Some(diag_meta) = diag.metadata {
            metadata
                .get_or_insert_with(Map::new)
                .insert("diagnostics".to_owned(), diag_meta);
        }
    }
    if let Some(radar_text) = radar.render_text() {
        append_tool_supplement(parts, &radar_text);
    }
    if let Some(radar_meta) = radar.to_metadata() {
        metadata
            .get_or_insert_with(Map::new)
            .insert("radar".to_owned(), radar_meta);
    }
}

async fn collect_scoped_radar(
    root: &Path,
    changed: &[String],
    groups: &[crate::turn::verify::RepoFileGroup],
) -> escape_tools::code_map::EditRadarReport {
    if groups.is_empty() {
        return escape_tools::code_map::collect_post_edit_radar(root, changed, false).await;
    }
    let mut combined = escape_tools::code_map::EditRadarReport::default();
    for group in groups {
        let report =
            escape_tools::code_map::collect_post_edit_radar(&group.repo_root, &group.files, false)
                .await;
        merge_radar(&mut combined, report);
    }
    combined
}

fn merge_radar(
    into: &mut escape_tools::code_map::EditRadarReport,
    other: escape_tools::code_map::EditRadarReport,
) {
    for (target, source) in [
        (&mut into.suggested_tests, other.suggested_tests),
        (&mut into.forgotten_partners, other.forgotten_partners),
        (&mut into.contract_warnings, other.contract_warnings),
        (&mut into.blast_radius_files, other.blast_radius_files),
        (&mut into.regressions, other.regressions),
    ] {
        for item in source {
            if !target.iter().any(|existing| existing == &item) {
                target.push(item);
            }
        }
    }
}

fn collect_mutated_code_files(
    root: &Path,
    tool_name: &str,
    input: &Map<String, Value>,
    metadata: Option<&Map<String, Value>>,
) -> Vec<String> {
    if !matches!(tool_name, "write" | "edit" | "patch" | "symbol_edit") {
        return Vec::new();
    }
    if tool_name == "symbol_edit"
        && input.get("operation").and_then(Value::as_str) == Some("preview")
    {
        return Vec::new();
    }

    let mut out = Vec::new();
    if let Some(files) = metadata
        .and_then(|m| m.get("files"))
        .and_then(Value::as_array)
    {
        for entry in files {
            if let Some(file) = entry.get("file").and_then(Value::as_str) {
                push_unique_code_file(root, file, &mut out);
            }
        }
    }
    if !out.is_empty() {
        return out;
    }

    match tool_name {
        "write" | "edit" => {
            if let Some(path) = input.get("path").and_then(Value::as_str) {
                push_unique_code_file(root, path, &mut out);
            }
        }
        "patch" => {
            if let Some(patch_text) = input.get("patchText").and_then(Value::as_str) {
                for target in escape_tools::patch::patch_targets(patch_text) {
                    push_unique_code_file(root, &target, &mut out);
                }
            }
        }
        "symbol_edit" => {
            if let Some(path) =
                crate::snapshot::symbol_edit_target_path(&Value::Object(input.clone()))
            {
                push_unique_code_file(root, &path, &mut out);
            }
        }
        _ => {}
    }
    out
}

fn push_unique_code_file(root: &Path, raw: &str, out: &mut Vec<String>) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let normalized = Path::new(trimmed).strip_prefix(root).map_or_else(
        |_| trimmed.to_owned(),
        |rel| rel.to_string_lossy().into_owned(),
    );
    if !normalized.is_empty()
        && crate::turn::verify::is_code_file(&normalized)
        && !out.iter().any(|existing| existing == &normalized)
    {
        out.push(normalized);
    }
}

fn append_tool_supplement(parts: &mut Vec<ToolContent>, supplement: &str) {
    if let Some(ToolContent::Text { text }) = parts
        .iter_mut()
        .rev()
        .find(|part| matches!(part, ToolContent::Text { .. }))
    {
        if !text.is_empty() {
            text.push_str("\n\n");
        }
        text.push_str(supplement);
    } else {
        parts.push(ToolContent::Text {
            text: supplement.to_owned(),
        });
    }
}
