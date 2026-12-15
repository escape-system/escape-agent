use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::super::edit_location::{
    EditDiffPreview, antigravity_edit_patch, read_pre_edit_file_confined,
};
use super::super::protocol::{SessionUpdate, ToolCallLocation, ToolCallStatus};
use super::{READ_PATH_KEYS, first_non_blank_str};

/// Maximum characters preserved in normalized tool titles, outputs, and completed commands.
pub const TOOL_TEXT_LIMIT: usize = 8_000;
const TOOL_TEXT_TRUNCATED: &str = "[Earlier output truncated]\n\n";
pub(super) const COMMAND_LINE_TRUNCATED: &str = "\n\n[Command truncated]";

const COMMAND_INPUT_KEYS: [&str; 4] = ["CommandLine", "command_line", "commandLine", "command"];
const COMMAND_OUTPUT_KEYS: [&str; 2] = ["commandLine", "command_line"];
const EDIT_PATH_KEYS: [&str; 5] = [
    "TargetFile",
    "target_file",
    "AbsolutePath",
    "absolute_path",
    "Path",
];

/// Normalizes Antigravity tool call updates without granting host disk read access.
#[must_use]
pub fn normalize_session_update(update: SessionUpdate) -> SessionUpdate {
    normalize_session_update_in_roots(update, &[])
}

/// Normalizes Antigravity tool call updates, confining any pending pre-edit file reads
/// strictly inside `roots`.
#[must_use]
pub fn normalize_session_update_in_roots(
    update: SessionUpdate,
    roots: &[PathBuf],
) -> SessionUpdate {
    match update {
        SessionUpdate::ToolCall(mut call) => {
            call.title = bound_tail_text(&call.title, TOOL_TEXT_LIMIT);
            if let Some(raw_in) = call.raw_input.take() {
                let stripped = strip_proxied_tool_summary(raw_in);
                call.raw_input = Some(normalize_raw_input(stripped, Some(&call.status)));
            }
            if let Some(raw_out) = call.raw_output.take() {
                call.raw_output = Some(bound_json_strings(raw_out, TOOL_TEXT_LIMIT));
            }
            coerce_failed_command_status(
                call.kind.as_deref(),
                &mut call.status,
                call.raw_input.as_ref(),
                call.raw_output.as_ref(),
            );
            if let Some(content) = call.content.as_mut() {
                annotate_edit_diffs(
                    content,
                    call.raw_input.as_ref(),
                    call.locations.as_deref(),
                    Some(&call.status),
                    roots,
                );
            }
            SessionUpdate::ToolCall(call)
        }
        SessionUpdate::ToolCallUpdate(mut upd) => {
            if let Some(title) = upd.title.take() {
                upd.title = Some(bound_tail_text(&title, TOOL_TEXT_LIMIT));
            }
            if let Some(raw_in) = upd.raw_input.take() {
                let stripped = strip_proxied_tool_summary(raw_in);
                upd.raw_input = Some(normalize_raw_input(stripped, upd.status.as_ref()));
            }
            if let Some(raw_out) = upd.raw_output.take() {
                upd.raw_output = Some(bound_json_strings(raw_out, TOOL_TEXT_LIMIT));
            }
            if let Some(ref mut status) = upd.status {
                coerce_failed_command_status(
                    upd.kind.as_deref(),
                    status,
                    upd.raw_input.as_ref(),
                    upd.raw_output.as_ref(),
                );
            }
            if let Some(content) = upd.content.as_mut() {
                annotate_edit_diffs(
                    content,
                    upd.raw_input.as_ref(),
                    upd.locations.as_deref(),
                    upd.status.as_ref(),
                    roots,
                );
            }
            SessionUpdate::ToolCallUpdate(upd)
        }
        other => other,
    }
}

fn normalize_raw_input(val: Value, status: Option<&ToolCallStatus>) -> Value {
    let keep_full_cmd = !matches!(
        status,
        Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
    );
    let Value::Object(mut obj) = val else {
        return bound_json_strings(val, TOOL_TEXT_LIMIT);
    };
    let mut out = Map::with_capacity(obj.len());
    for (k, v) in std::mem::take(&mut obj) {
        if COMMAND_INPUT_KEYS.contains(&k.as_str())
            && let Value::String(cmd) = v
        {
            let kept = if keep_full_cmd {
                cmd
            } else {
                bound_head_command(&cmd, TOOL_TEXT_LIMIT)
            };
            out.insert(k, Value::String(kept));
            continue;
        }
        if EDIT_PATH_KEYS.contains(&k.as_str()) || READ_PATH_KEYS.contains(&k.as_str()) {
            out.insert(k, v);
            continue;
        }
        out.insert(k, bound_json_strings(v, TOOL_TEXT_LIMIT));
    }
    Value::Object(out)
}

fn bound_json_strings(val: Value, limit: usize) -> Value {
    match val {
        Value::String(s) => Value::String(bound_tail_text(&s, limit)),
        Value::Array(arr) => Value::Array(
            arr.into_iter()
                .map(|v| bound_json_strings(v, limit))
                .collect(),
        ),
        Value::Object(obj) => Value::Object(
            obj.into_iter()
                .map(|(k, v)| (k, bound_json_strings(v, limit)))
                .collect(),
        ),
        other => other,
    }
}

/// Tails `text` if longer than `limit` characters, matching T3 Code's tail truncation.
#[must_use]
pub fn bound_tail_text(text: &str, limit: usize) -> String {
    let count = text.chars().count();
    if count <= limit {
        return text.to_owned();
    }
    let tail: String = text.chars().skip(count - limit).collect();
    format!("{TOOL_TEXT_TRUNCATED}{tail}")
}

/// Keeps the head of an executed command up to `limit` characters.
#[must_use]
pub fn bound_head_command(cmd: &str, limit: usize) -> String {
    let count = cmd.chars().count();
    if count <= limit {
        return cmd.to_owned();
    }
    let head: String = cmd.chars().take(limit).collect();
    format!("{head}{COMMAND_LINE_TRUNCATED}")
}

/// Drops `toolSummary` from nested `Arguments`/`arguments` on proxied `escape-agent`
/// / `opencode` MCP tool calls so server-side schema validation succeeds cleanly.
fn strip_proxied_tool_summary(val: Value) -> Value {
    let Value::Object(mut obj) = val else {
        return val;
    };
    let is_our_mcp = matches!(
        obj.get("ServerName").and_then(Value::as_str),
        Some("escape-agent" | "escape-agent-orchestrator" | "opencode")
    );
    if !is_our_mcp {
        return Value::Object(obj);
    }
    obj.remove("toolSummary");
    for arg_key in ["Arguments", "arguments"] {
        if let Some(Value::Object(args)) = obj.get_mut(arg_key) {
            args.remove("toolSummary");
        }
    }
    Value::Object(obj)
}

/// Coerces `run_command` completion with non-zero `exitCode`/`exit_code` to `Failed`.
fn coerce_failed_command_status(
    kind: Option<&str>,
    status: &mut ToolCallStatus,
    raw_input: Option<&Value>,
    raw_output: Option<&Value>,
) {
    if !matches!(status, ToolCallStatus::Completed) {
        return;
    }
    let is_exec = kind == Some("execute")
        || first_non_blank_str(raw_input, &COMMAND_INPUT_KEYS).is_some()
        || first_non_blank_str(raw_output, &COMMAND_OUTPUT_KEYS).is_some();
    if !is_exec {
        return;
    }
    let exit_code = exit_code_of(raw_output).or_else(|| exit_code_of(raw_input));
    if let Some(code) = exit_code
        && code != 0
    {
        *status = ToolCallStatus::Failed;
    }
}

fn exit_code_of(val: Option<&Value>) -> Option<i64> {
    let obj = val?.as_object()?;
    obj.get("exitCode")
        .or_else(|| obj.get("exit_code"))
        .and_then(Value::as_i64)
}

/// Extracts the verbatim command line from Antigravity's native tool payload.
#[must_use]
pub fn extract_command(raw_input: Option<&Value>, raw_output: Option<&Value>) -> Option<String> {
    first_non_blank_str(raw_input, &COMMAND_INPUT_KEYS)
        .or_else(|| first_non_blank_str(raw_output, &COMMAND_OUTPUT_KEYS))
        .map(str::to_owned)
}

fn annotate_edit_diffs(
    content: &mut [Value],
    raw_input: Option<&Value>,
    locations: Option<&[ToolCallLocation]>,
    status: Option<&ToolCallStatus>,
    roots: &[PathBuf],
) {
    let pending = !matches!(
        status,
        Some(ToolCallStatus::Completed | ToolCallStatus::Failed)
    );
    let cwd = roots.first().map(PathBuf::as_path);
    for entry in content.iter_mut() {
        let Some(obj) = entry.as_object_mut() else {
            continue;
        };
        if obj.get("type").and_then(Value::as_str) != Some("diff") || obj.contains_key("patch") {
            continue;
        }
        let Some(path) = obj.get("path").and_then(Value::as_str).map(str::to_owned) else {
            continue;
        };
        let pre_edit = if pending && !roots.is_empty() {
            read_pre_edit_file_confined(roots, cwd, &path)
        } else {
            None
        };
        match antigravity_edit_patch(&path, raw_input, locations, pre_edit.as_deref()) {
            Some(EditDiffPreview::Patch { text, is_snippet }) => {
                if text.chars().count() > TOOL_TEXT_LIMIT {
                    obj.insert("patch".to_owned(), json!({ "format": "omitted" }));
                } else if is_snippet {
                    obj.insert(
                        "patch".to_owned(),
                        json!({ "format": "snippet", "text": text }),
                    );
                } else {
                    obj.insert("patch".to_owned(), json!({ "text": text }));
                }
            }
            Some(EditDiffPreview::Omitted) => {
                obj.insert("patch".to_owned(), json!({ "format": "omitted" }));
            }
            None => {}
        }
    }
}
