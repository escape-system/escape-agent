use std::fmt::Write as _;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use super::super::edit_location::{
    EditDiffPreview, antigravity_edit_patch, read_pre_edit_file_confined,
};
use super::super::protocol::{ContentBlock, SessionUpdate, ToolCallLocation, ToolCallStatus};
use super::{READ_PATH_KEYS, first_non_blank_str};

/// Maximum characters preserved in normalized tool titles, outputs, and completed commands.
pub const TOOL_TEXT_LIMIT: usize = 8_000;
const TOOL_CONTENT_MAX_ITEMS: usize = 64;
const TOOL_JSON_MAX_ENTRIES: usize = 64;
const TOOL_JSON_MAX_DEPTH: usize = 10;
const INLINE_DATA_URI_MIN_LEN: usize = 2_048;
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
                normalize_tool_content(content);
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
                normalize_tool_content(content);
            }
            SessionUpdate::ToolCallUpdate(upd)
        }
        SessionUpdate::UserMessageChunk(mut chunk) => {
            sanitize_content_block(&mut chunk.content);
            SessionUpdate::UserMessageChunk(chunk)
        }
        SessionUpdate::AgentMessageChunk(mut chunk) => {
            sanitize_content_block(&mut chunk.content);
            SessionUpdate::AgentMessageChunk(chunk)
        }
        SessionUpdate::AgentThoughtChunk(mut chunk) => {
            sanitize_content_block(&mut chunk.content);
            SessionUpdate::AgentThoughtChunk(chunk)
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
    bound_json_value(val, limit, 0)
}

fn bound_json_value(val: Value, limit: usize, depth: usize) -> Value {
    if depth >= TOOL_JSON_MAX_DEPTH {
        return Value::String("[Nested value truncated]".to_owned());
    }
    match val {
        Value::String(s) => Value::String(bound_tail_text(&strip_inline_data_uris(&s), limit)),
        Value::Array(arr) => {
            let total = arr.len();
            let mut out: Vec<Value> = arr
                .into_iter()
                .take(TOOL_JSON_MAX_ENTRIES)
                .map(|v| bound_json_value(v, limit, depth + 1))
                .collect();
            if total > TOOL_JSON_MAX_ENTRIES {
                out.push(Value::String(format!(
                    "[{} additional array items omitted]",
                    total - TOOL_JSON_MAX_ENTRIES
                )));
            }
            Value::Array(out)
        }
        Value::Object(obj) => {
            let total = obj.len();
            let mut out = Map::with_capacity(total.min(TOOL_JSON_MAX_ENTRIES) + 1);
            for (k, v) in obj.into_iter().take(TOOL_JSON_MAX_ENTRIES) {
                out.insert(k, bound_json_value(v, limit, depth + 1));
            }
            if total > TOOL_JSON_MAX_ENTRIES {
                out.insert(
                    "_truncatedKeys".to_owned(),
                    Value::from(total - TOOL_JSON_MAX_ENTRIES),
                );
            }
            Value::Object(out)
        }
        other => other,
    }
}

/// Replaces oversized inline `data:<mime>;base64,...` URIs inside text strings
/// with compact placeholders so raw image/PDF blobs never flood SSE or SQLite.
#[must_use]
pub fn strip_inline_data_uris(text: &str) -> String {
    if text.len() < INLINE_DATA_URI_MIN_LEN || !text.contains("data:") {
        return text.to_owned();
    }
    let mut out = String::with_capacity(text.len().min(TOOL_TEXT_LIMIT));
    let mut rest = text;
    while let Some(pos) = rest.find("data:") {
        out.push_str(&rest[..pos]);
        let candidate = &rest[pos..];
        let Some((header, after_comma)) = candidate.split_once(',') else {
            out.push_str(candidate);
            return out;
        };
        if header.len() <= 128 && header.to_ascii_lowercase().contains(";base64") {
            let payload_end = after_comma
                .find(|ch: char| {
                    ch.is_whitespace() || matches!(ch, '"' | '\'' | ')' | ']' | '}' | '>' | ',')
                })
                .unwrap_or(after_comma.len());
            if payload_end >= INLINE_DATA_URI_MIN_LEN {
                let mime = header[5..].split(';').next().unwrap_or("binary").trim();
                let approx_bytes = payload_end * 3 / 4;
                let _ = write!(out, "[inline {mime} data omitted: {approx_bytes} bytes]");
                rest = &after_comma[payload_end..];
                continue;
            }
        }
        out.push_str("data:");
        rest = &candidate[5..];
    }
    out.push_str(rest);
    out
}

fn sanitize_content_block(block: &mut ContentBlock) {
    match block {
        ContentBlock::Text { text, .. } => {
            if text.len() >= INLINE_DATA_URI_MIN_LEN && text.contains("data:") {
                *text = strip_inline_data_uris(text);
            }
            if text.chars().count() > TOOL_TEXT_LIMIT {
                *text = bound_tail_text(text, TOOL_TEXT_LIMIT);
            }
        }
        ContentBlock::Image {
            mime_type,
            data,
            uri,
        } if data.len() >= INLINE_DATA_URI_MIN_LEN => {
            let approx_bytes = data.len() * 3 / 4;
            let suffix = uri
                .as_deref()
                .map(|u| format!(" ({u})"))
                .unwrap_or_default();
            *block = ContentBlock::text(format!(
                "[image {mime_type}{suffix}: {approx_bytes} bytes omitted]"
            ));
        }
        ContentBlock::Audio { mime_type, data } if data.len() >= INLINE_DATA_URI_MIN_LEN => {
            let approx_bytes = data.len() * 3 / 4;
            *block =
                ContentBlock::text(format!("[audio {mime_type}: {approx_bytes} bytes omitted]"));
        }
        ContentBlock::Resource { resource } => {
            if let Some(text) = resource.text.as_mut() {
                if text.len() >= INLINE_DATA_URI_MIN_LEN && text.contains("data:") {
                    *text = strip_inline_data_uris(text);
                }
                if text.chars().count() > TOOL_TEXT_LIMIT {
                    *text = bound_tail_text(text, TOOL_TEXT_LIMIT);
                }
            }
            if let Some(blob) = resource.blob.as_ref()
                && blob.len() >= INLINE_DATA_URI_MIN_LEN
            {
                let approx_bytes = blob.len() * 3 / 4;
                let mime = resource.mime_type.as_deref().unwrap_or("binary");
                resource.text = Some(format!(
                    "[binary resource {mime}: {approx_bytes} bytes omitted]"
                ));
                resource.blob = None;
            }
        }
        _ => {}
    }
}

fn normalize_tool_content(content: &mut Vec<Value>) {
    let original_len = content.len();
    if original_len > TOOL_CONTENT_MAX_ITEMS {
        content.truncate(TOOL_CONTENT_MAX_ITEMS);
    }
    for entry in content.iter_mut() {
        sanitize_tool_content_item(entry);
    }
    if original_len > TOOL_CONTENT_MAX_ITEMS {
        content.push(json!({
            "type": "content",
            "content": {
                "type": "text",
                "text": format!("[{} additional content items omitted]", original_len - TOOL_CONTENT_MAX_ITEMS),
            }
        }));
    }
}

fn sanitize_tool_content_item(entry: &mut Value) {
    let Some(obj) = entry.as_object_mut() else {
        return;
    };
    let kind = obj.get("type").and_then(Value::as_str).unwrap_or_default();
    match kind {
        "content" => {
            if let Some(inner) = obj.get_mut("content") {
                sanitize_media_or_text_block(inner);
            }
        }
        "diff" => {
            let has_patch = obj.contains_key("patch");
            for key in ["oldText", "newText"] {
                if let Some(Value::String(text)) = obj.get_mut(key) {
                    let count = text.chars().count();
                    if has_patch && count > TOOL_TEXT_LIMIT {
                        *text = format!("[{key} omitted ({count} chars); see patch]");
                    } else if count > TOOL_TEXT_LIMIT {
                        *text = bound_tail_text(&strip_inline_data_uris(text), TOOL_TEXT_LIMIT);
                    }
                }
            }
        }
        "text" | "image" | "audio" | "resource" => sanitize_media_or_text_block(entry),
        _ => {}
    }
}

fn sanitize_media_or_text_block(block: &mut Value) {
    let Some(obj) = block.as_object_mut() else {
        return;
    };
    let kind = obj
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    match kind.as_str() {
        "text" => {
            if let Some(Value::String(text)) = obj.get_mut("text") {
                let stripped = strip_inline_data_uris(text);
                *text = bound_tail_text(&stripped, TOOL_TEXT_LIMIT);
            }
        }
        "image" | "audio" => {
            let data_len = obj.get("data").and_then(Value::as_str).map_or(0, str::len);
            if data_len >= INLINE_DATA_URI_MIN_LEN {
                let mime = obj
                    .get("mimeType")
                    .and_then(Value::as_str)
                    .unwrap_or(kind.as_str())
                    .to_owned();
                let approx_bytes = data_len * 3 / 4;
                let uri = obj.get("uri").and_then(Value::as_str).map(str::to_owned);
                let suffix = uri
                    .as_deref()
                    .map(|u| format!(" ({u})"))
                    .unwrap_or_default();
                obj.clear();
                obj.insert("type".to_owned(), Value::String("text".to_owned()));
                obj.insert(
                    "text".to_owned(),
                    Value::String(format!(
                        "[{kind} {mime}{suffix}: {approx_bytes} bytes omitted]"
                    )),
                );
            }
        }
        "resource" => {
            if let Some(res) = obj.get_mut("resource").and_then(Value::as_object_mut) {
                if let Some(Value::String(text)) = res.get_mut("text") {
                    let stripped = strip_inline_data_uris(text);
                    *text = bound_tail_text(&stripped, TOOL_TEXT_LIMIT);
                }
                if let Some(blob_len) = res.get("blob").and_then(Value::as_str).map(str::len)
                    && blob_len >= INLINE_DATA_URI_MIN_LEN
                {
                    let mime = res
                        .get("mimeType")
                        .and_then(Value::as_str)
                        .unwrap_or("binary")
                        .to_owned();
                    let approx_bytes = blob_len * 3 / 4;
                    res.remove("blob");
                    res.insert(
                        "text".to_owned(),
                        Value::String(format!(
                            "[binary resource {mime}: {approx_bytes} bytes omitted]"
                        )),
                    );
                }
            }
        }
        _ => {}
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
        Some("escape-agent" | "escape-agent-orchestrator")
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
