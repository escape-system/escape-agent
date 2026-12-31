//! Projection of unified [`AcpManagerEvent`] updates onto [`HarnessStreamEvent`]
//! chunks with canonical `OpenCode` tool normalization.

use std::sync::Arc;

use escape_antigravity::acp::{AcpManagerEvent, ExternalAgentDriver};
use escape_runtime::{HarnessStreamEvent, HarnessToolStatus, HarnessTurnRequest};
use escape_types::{is_escape_mcp_server_name, normalize_vendor_tool_call};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use super::outcome::UsageAccumulator;
use super::permissions::decide_driver_permission;

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_driver_event(
    driver: &Arc<dyn ExternalAgentDriver>,
    request: &HarnessTurnRequest,
    active_sid: &str,
    event: AcpManagerEvent,
    tx: &mpsc::UnboundedSender<HarnessStreamEvent>,
    emitted_output: &mut bool,
    usage: &mut UsageAccumulator,
    permission_tasks: &mut JoinSet<()>,
) {
    while permission_tasks.try_join_next().is_some() {}
    match event {
        AcpManagerEvent::SessionUpdate { session_id, update } if session_id == active_sid => {
            project_session_update(&update, tx, emitted_output, usage);
        }
        AcpManagerEvent::PermissionRequested { request: perm } if perm.session_id == active_sid => {
            let driver = Arc::clone(driver);
            let req = request.clone();
            let bridge_attached = driver.mcp_bridge_attached();
            permission_tasks.spawn(async move {
                let chosen = decide_driver_permission(&req, &perm, bridge_attached).await;
                let _ = driver
                    .reply_permission(&perm.request_id, chosen.as_deref())
                    .await;
            });
        }
        AcpManagerEvent::QuestionRequested { request: question }
            if question.session_id.as_deref() == Some(active_sid) =>
        {
            let _ = tx.send(HarnessStreamEvent::QuestionRequested {
                request_id: question.request_id,
            });
        }
        AcpManagerEvent::QuestionResolved { request_id } => {
            let _ = tx.send(HarnessStreamEvent::QuestionResolved { request_id });
        }
        _ => {}
    }
}

/// Abort all in-flight permission decision tasks so cancelled or finished turns
/// never leave unanswered asks parked in `PermissionBroker`, and wait briefly
/// for cancellation cleanup to settle.
pub(super) async fn cleanup_permission_tasks(tasks: &mut JoinSet<()>) {
    tasks.abort_all();
    let _ = tokio::time::timeout(std::time::Duration::from_millis(250), async {
        while tasks.join_next().await.is_some() {}
    })
    .await;
}

fn project_session_update(
    update: &Value,
    tx: &mpsc::UnboundedSender<HarnessStreamEvent>,
    emitted_output: &mut bool,
    usage: &mut UsageAccumulator,
) {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = chunk_text(update) {
                *emitted_output = true;
                let _ = tx.send(HarnessStreamEvent::TextDelta(text));
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = chunk_text(update) {
                *emitted_output = true;
                let _ = tx.send(HarnessStreamEvent::ReasoningDelta(text));
            }
        }
        "tool_call" => {
            let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            *emitted_output = true;
            let raw_name = update.get("name").and_then(Value::as_str);
            let title = update.get("title").and_then(Value::as_str);
            let acp_kind = update.get("kind").and_then(Value::as_str);
            let resolved = resolve_tool_call(raw_name, acp_kind, title, update.get("rawInput"));
            let name = resolved.name.unwrap_or_else(|| "tool".to_owned());
            let input = resolved.input.clone().unwrap_or_else(|| json!({}));
            let _ = tx.send(HarnessStreamEvent::ToolCallStart {
                id: id.to_owned(),
                name: name.clone(),
                input,
                native: resolved.native.clone(),
            });
            if let Some(status) = parse_tool_status(update.get("status").and_then(Value::as_str))
                && matches!(
                    status,
                    HarnessToolStatus::Completed | HarnessToolStatus::Failed
                )
            {
                let output = extract_tool_output(update);
                let error = (status == HarnessToolStatus::Failed)
                    .then(|| output.clone().unwrap_or_else(|| format!("{name} failed")));
                let _ = tx.send(HarnessStreamEvent::ToolCallUpdate {
                    id: id.to_owned(),
                    status,
                    name: Some(name),
                    input: resolved.input,
                    output,
                    error,
                    metadata: tool_metadata(
                        title,
                        resolved.proxied.as_ref(),
                        update.get("rawOutput"),
                    ),
                    native: resolved.native,
                });
            }
        }
        "tool_call_update" => {
            let Some(id) = update.get("toolCallId").and_then(Value::as_str) else {
                return;
            };
            let status = parse_tool_status(update.get("status").and_then(Value::as_str))
                .unwrap_or(HarnessToolStatus::InProgress);
            let output = extract_tool_output(update);
            let raw_name = update.get("name").and_then(Value::as_str);
            let title = update.get("title").and_then(Value::as_str);
            let acp_kind = update.get("kind").and_then(Value::as_str);
            let resolved = resolve_tool_call(raw_name, acp_kind, title, update.get("rawInput"));
            let error = (status == HarnessToolStatus::Failed).then(|| {
                output
                    .clone()
                    .or_else(|| resolved.name.clone())
                    .unwrap_or_else(|| "tool failed".to_owned())
            });
            let _ = tx.send(HarnessStreamEvent::ToolCallUpdate {
                id: id.to_owned(),
                status,
                name: resolved.name,
                input: resolved.input,
                output,
                error,
                metadata: tool_metadata(title, resolved.proxied.as_ref(), update.get("rawOutput")),
                native: resolved.native,
            });
        }
        "usage_update" => update_usage_accumulator(update, usage),
        _ => {}
    }
}

struct ResolvedToolCall {
    name: Option<String>,
    input: Option<Value>,
    proxied: Option<Value>,
    native: Option<Value>,
}

fn resolve_tool_call(
    raw_name: Option<&str>,
    acp_kind: Option<&str>,
    title: Option<&str>,
    raw_input: Option<&Value>,
) -> ResolvedToolCall {
    if let Some(obj) = raw_input.and_then(Value::as_object)
        && let Some(server) = obj.get("ServerName").and_then(Value::as_str)
        && is_escape_mcp_server_name(server)
        && let Some(tool_name) = obj
            .get("ToolName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        let args = obj
            .get("Arguments")
            .or_else(|| obj.get("arguments"))
            .cloned()
            .unwrap_or_else(|| json!({}));
        let normalized = normalize_vendor_tool_call(Some(tool_name), None, Some(&args), None);
        return ResolvedToolCall {
            name: Some(normalized.name),
            input: normalized.input,
            proxied: Some(json!({
                "server": server,
                "tool": tool_name,
            })),
            native: Some(json!({
                "source": "mcp_bridge",
                "server": server,
                "tool": tool_name,
            })),
        };
    }

    if raw_name.is_none() && acp_kind.is_none() && title.is_none() {
        return ResolvedToolCall {
            name: None,
            input: raw_input.cloned(),
            proxied: None,
            native: None,
        };
    }

    let normalized = normalize_vendor_tool_call(raw_name, acp_kind, raw_input, title);
    let raw_label = normalized
        .raw_name
        .clone()
        .or_else(|| title.map(str::to_owned))
        .unwrap_or_else(|| normalized.name.clone());
    let mut native = json!({
        "source": "acp",
        "tool": raw_label,
    });
    if raw_label != normalized.name
        && let Some(obj) = native.as_object_mut()
    {
        obj.insert("rawTool".to_owned(), json!(raw_label));
    }
    ResolvedToolCall {
        name: Some(normalized.name),
        input: normalized.input,
        proxied: None,
        native: Some(native),
    }
}

fn tool_metadata(
    title: Option<&str>,
    proxied: Option<&Value>,
    raw_output: Option<&Value>,
) -> Option<Value> {
    let mut map = serde_json::Map::new();
    if let Some(title) = title {
        map.insert("title".to_owned(), json!(title));
    }
    if let Some(proxied) = proxied {
        map.insert("proxiedMCP".to_owned(), proxied.clone());
    }
    if let Some(obj) = raw_output.and_then(Value::as_object) {
        for key in ["exit", "exitCode", "exit_code", "returnCode", "return_code"] {
            if let Some(code) = obj.get(key).and_then(Value::as_i64) {
                map.insert("exit".to_owned(), json!(code));
                break;
            }
        }
    }
    (!map.is_empty()).then_some(Value::Object(map))
}

fn first_positive_i64(update: &Value, keys: &[&str]) -> Option<i64> {
    keys.iter()
        .find_map(|key| update.get(*key).and_then(Value::as_i64))
        .filter(|&v| v > 0)
}

fn update_usage_accumulator(update: &Value, usage: &mut UsageAccumulator) {
    if let Some(used) = first_positive_i64(update, &["used", "inputTokens", "input_tokens"]) {
        usage.input = used;
    }
    if let Some(output) = first_positive_i64(update, &["output", "outputTokens", "output_tokens"]) {
        usage.output = output;
    }
    if let Some(reasoning) = first_positive_i64(
        update,
        &[
            "reasoning",
            "thoughts",
            "reasoningTokens",
            "reasoning_tokens",
        ],
    ) {
        usage.reasoning = reasoning;
    }
    if let Some(cache_read) =
        first_positive_i64(update, &["cacheRead", "cache_read", "cachedTokens"])
    {
        usage.cache_read = cache_read;
    }
    if let Some(amount) = update.pointer("/cost/amount").and_then(Value::as_f64)
        && amount.is_finite()
        && amount >= 0.0
    {
        usage.cost = amount;
    }
}

fn chunk_text(update: &Value) -> Option<String> {
    let content = update.get("content")?;
    if content.get("type").and_then(Value::as_str) == Some("text") {
        return content
            .get("text")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    None
}

fn parse_tool_status(raw: Option<&str>) -> Option<HarnessToolStatus> {
    match raw? {
        "pending" => Some(HarnessToolStatus::Pending),
        "in_progress" => Some(HarnessToolStatus::InProgress),
        "completed" => Some(HarnessToolStatus::Completed),
        "failed" => Some(HarnessToolStatus::Failed),
        _ => None,
    }
}

const MAX_EXTRACTED_TOOL_OUTPUT_CHARS: usize = 16_000;

fn bound_tool_output(raw: &str) -> String {
    let redacted = escape_antigravity::acp::strip_inline_data_uris(raw);
    let count = redacted.chars().count();
    if count <= MAX_EXTRACTED_TOOL_OUTPUT_CHARS {
        return redacted;
    }
    let tail: String = redacted
        .chars()
        .skip(count - MAX_EXTRACTED_TOOL_OUTPUT_CHARS)
        .collect();
    format!("[Earlier output truncated]\n\n{tail}")
}

fn extract_tool_output(update: &Value) -> Option<String> {
    if let Some(raw) = update.get("rawOutput") {
        match raw {
            Value::String(s) if !s.trim().is_empty() => return Some(bound_tool_output(s)),
            Value::Object(obj) => {
                for key in ["output", "stdout", "text", "content", "message", "error"] {
                    if let Some(val) = obj.get(key).and_then(Value::as_str)
                        && !val.trim().is_empty()
                    {
                        return Some(bound_tool_output(val));
                    }
                }
                if let Ok(pretty) = serde_json::to_string_pretty(raw) {
                    return Some(bound_tool_output(&pretty));
                }
            }
            _ => {}
        }
    }
    let items = update.get("content").and_then(Value::as_array)?;
    let mut parts = Vec::new();
    for item in items {
        if let Some(text) = item
            .pointer("/content/text")
            .and_then(Value::as_str)
            .or_else(|| item.get("text").and_then(Value::as_str))
            && !text.trim().is_empty()
        {
            parts.push(escape_antigravity::acp::strip_inline_data_uris(text));
        }
    }
    (!parts.is_empty()).then(|| bound_tool_output(&parts.join("\n")))
}
