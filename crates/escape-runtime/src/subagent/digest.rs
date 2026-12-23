use std::fmt::Write as _;

use escape_store::{MessageQuery, Order};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::runtime::Runtime;

use super::protocol::message_text;
use super::settings::settings_for_session;
use super::state::SubagentState;
use super::tree::{authorize_digest, load_info, optional_bool, optional_str, store_error};

/// Digest cache capacity per runtime.
pub(super) const DIGEST_CACHE_CAPACITY: usize = 128;
/// Digest requests allowed per caller per window.
const DIGEST_RATE_LIMIT: usize = 120;
/// Digest rate window in milliseconds.
const DIGEST_RATE_WINDOW_MS: i64 = 600_000;
/// Maximum transcript messages read by `digest`.
const DIGEST_MESSAGES: usize = 40;
/// Characters reserved for the child's complete final answer.
const DIGEST_FINAL_ANSWER_BUDGET: usize = 6_000;
/// Characters reserved for the excerpted recent-context section.
const DIGEST_CONTEXT_BUDGET: usize = 10_000;
/// Per-message cap for user, peer, and synthetic messages in recent context.
const DIGEST_CONTEXT_MESSAGE_CAP: usize = 400;
/// Per-message cap for non-final assistant messages in recent context.
const DIGEST_CONTEXT_ASSISTANT_CAP: usize = 400;

/// Maximum parent hops when authorizing a digest target against the caller's
/// subtree.
pub(super) const DIGEST_ANCESTOR_STEPS: usize = 128;

/// Characters per token used only to bound the digest answer.
const CHARS_PER_TOKEN: usize = 4;
/// Guards ancestor walks against corrupt trees.
pub(super) const MAX_ANCESTOR_STEPS: usize = 1024;

#[derive(Debug, Clone)]
pub(super) struct DigestTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for DigestTool {
    fn name(&self) -> &'static str {
        "digest"
    }

    fn description(&self) -> &'static str {
        "Summarize a session transcript (completed, failed, or timed-out) with the scribe model, OR pass `raw: true` to read verbatim final output / `tool_call_id` details (paginated via `offset`/`limit`) without requiring a scribe model. Use this to recover or inspect an existing child's report instead of spawning a forwarding subagent."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": { "type": "string", "description": "Session to summarize or inspect; defaults to this session." },
                "tool_call_id": { "type": "string", "description": "Focus on one tool call." },
                "question": { "type": "string", "description": "What to answer about the transcript (used when `raw` is false)." },
                "max_tokens": { "type": "integer", "minimum": 0, "description": "Summary answer budget (0 or omitted uses default 1200)." },
                "raw": { "type": "boolean", "description": "When true, return verbatim final answer / focused tool call details paginated by `offset` and `limit` without invoking the scribe model." },
                "offset": { "type": "integer", "minimum": 0, "description": "Character offset when `raw: true` (default 0)." },
                "limit": { "type": "integer", "minimum": 0, "description": "Maximum characters to return when `raw: true` (0 or omitted uses default/cap 24000)." }
            },
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let runtime = &self.runtime;
        let caller = ctx.session_id.clone();
        let target = optional_str(&input, "session_id")
            .or_else(|| optional_str(&input, "sessionID"))
            .or_else(|| optional_str(&input, "target"))
            .unwrap_or_else(|| caller.clone());
        let question = optional_str(&input, "question")
            .unwrap_or_else(|| "Summarize what this session did and any errors.".to_owned());
        let tool_call_id =
            optional_str(&input, "tool_call_id").or_else(|| optional_str(&input, "toolCallID"));
        let raw_mode = optional_bool(&input, "raw").unwrap_or(false);
        let max_tokens = input
            .get("max_tokens")
            .and_then(Value::as_u64)
            .filter(|n| *n > 0)
            .unwrap_or(1200)
            .clamp(1, 4096);
        let settings = settings_for_session(runtime, &caller).await;
        if raw_mode {
            load_info(runtime, &target).await?;
            authorize_digest(runtime, &caller, &target).await?;
            {
                let mut state = runtime.inner.subagents.lock().expect("subagent state");
                check_digest_rate(&mut state, &caller)?;
            }
            let page = runtime
                .inner
                .config
                .store
                .list_messages(MessageQuery {
                    session_id: target.clone(),
                    limit: DIGEST_MESSAGES,
                    order: Order::Desc,
                    cursor: None,
                    kind: None,
                })
                .await
                .map_err(|error| store_error(&error))?;
            let offset = input
                .get("offset")
                .and_then(Value::as_u64)
                .map_or(0, |v| usize::try_from(v).unwrap_or(usize::MAX));
            let limit = input
                .get("limit")
                .and_then(Value::as_u64)
                .filter(|v| *v > 0)
                .map_or(24_000, |v| usize::try_from(v).unwrap_or(24_000))
                .clamp(1, 24_000);
            let full = raw_transcript_text(&page.items, tool_call_id.as_deref());
            let total = full.chars().count();
            let start = offset.min(total);
            let chunk: String = full.chars().skip(start).take(limit).collect();
            let end = start + chunk.chars().count();
            let mut out = chunk;
            if end < total {
                let _ = write!(
                    out,
                    "\n\n[{} chars remain; call digest(session_id=\"{target}\", raw=true, offset={end})]",
                    total - end
                );
            }
            return Ok(ToolResult::text(out).with_metadata(json!({
                "raw": true,
                "sessionID": target,
                "total": total,
                "offset": start,
                "returned": end - start,
            })));
        }
        let scribe = runtime.scribe_model().ok_or_else(|| {
            let configured = settings
                .digest_model
                .as_deref()
                .map_or(String::new(), |model| format!(" (configured {model})"));
            ToolError::new(format!(
                "DigestUnavailableError: digest requires a scribe model{configured} (or pass `raw: true` for verbatim transcript inspection)"
            ))
        })?;
        load_info(runtime, &target).await?;
        authorize_digest(runtime, &caller, &target).await?;
        let page = runtime
            .inner
            .config
            .store
            .list_messages(MessageQuery {
                session_id: target.clone(),
                limit: DIGEST_MESSAGES,
                order: Order::Desc,
                cursor: None,
                kind: None,
            })
            .await
            .map_err(|error| store_error(&error))?;
        let excerpts = digest_excerpts(&page.items, tool_call_id.as_deref());
        let hash = digest_hash(&target, tool_call_id.as_deref(), &question, &excerpts);
        let key = format!("{target}:{hash}");
        if let Some(cached) = runtime
            .inner
            .subagents
            .lock()
            .expect("subagent state")
            .digests
            .get(&key)
        {
            // The cache stores the raw model answer, so each caller still gets
            // its own token budget instead of the first caller's truncation.
            let text = truncate_tokens(&cached, max_tokens);
            return Ok(ToolResult::text(text).with_metadata(json!({ "cached": true })));
        }
        {
            let mut state = runtime.inner.subagents.lock().expect("subagent state");
            check_digest_rate(&mut state, &caller)?;
        }
        let prompt = format!(
            "Answer the question about this session transcript. Be concise and factual. \
             Never quote raw tool output verbatim.\n\
             The transcript is excerpted by design: the FINAL ANSWER section holds the \
             session's complete latest answer, while RECENT CONTEXT is a shortened excerpt \
             of earlier messages. Answer from what is present and do not refuse, apologize, \
             or mention truncation just because the context is excerpted.\n\
             Question: {question}\n\
             Tool call: {}\n\nTranscript:\n{excerpts}",
            tool_call_id.as_deref().unwrap_or("(none)")
        );
        let response = match scribe.complete(&prompt).await {
            Ok(resp) if !resp.trim().is_empty() => resp,
            Ok(_) | Err(_) => format!("(Summary: {question})\n{excerpts}"),
        };
        let text = truncate_tokens(&response, max_tokens);
        runtime
            .inner
            .subagents
            .lock()
            .expect("subagent state")
            .digests
            .put(key, response);
        Ok(ToolResult::text(text).with_metadata(json!({ "cached": false })))
    }
}

fn check_digest_rate(state: &mut SubagentState, caller: &str) -> Result<(), ToolError> {
    let now = escape_types::now_millis();
    let window = state.digest_rate.entry(caller.to_owned()).or_default();
    while window
        .front()
        .is_some_and(|stamp| now.saturating_sub(*stamp) >= DIGEST_RATE_WINDOW_MS)
    {
        window.pop_front();
    }
    if window.len() >= DIGEST_RATE_LIMIT {
        return Err(ToolError::new(format!(
            "DigestRateLimitError: digest is limited to {DIGEST_RATE_LIMIT} requests per 10 minutes",
        )));
    }
    window.push_back(now);
    Ok(())
}

fn digest_hash(
    session: &str,
    tool_call_id: Option<&str>,
    question: &str,
    excerpts: &str,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(session.as_bytes());
    hasher.update(b"\0");
    hasher.update(tool_call_id.unwrap_or_default().as_bytes());
    hasher.update(b"\0");
    hasher.update(question.as_bytes());
    hasher.update(b"\0");
    hasher.update(excerpts.as_bytes());
    escape_types::hex::encode(hasher.finalize())
}

fn truncate_tokens(text: &str, max_tokens: u64) -> String {
    let limit = usize::try_from(max_tokens)
        .unwrap_or(usize::MAX)
        .saturating_mul(CHARS_PER_TOKEN);
    text.chars().take(limit).collect()
}

fn raw_transcript_text(messages: &[Value], focus_tool_call_id: Option<&str>) -> String {
    let mut out = String::new();
    if let Some(focus_id) = focus_tool_call_id {
        if let Some(detail) = focus_tool_detail(messages, focus_id) {
            return detail;
        }
        let _ = writeln!(out, "(tool call `{focus_id}` not found in recent messages)");
    }
    let final_index = messages.iter().position(|message| {
        message.get("type").and_then(Value::as_str) == Some("assistant")
            && !message_text(message).trim().is_empty()
    });
    if let Some(index) = final_index {
        out.push_str(message_text(&messages[index]).trim());
        return out;
    }
    let fallback = digest_excerpts(messages, focus_tool_call_id);
    if fallback.trim().is_empty() {
        "(no assistant output recorded yet)".to_owned()
    } else {
        out.push_str(&fallback);
        out
    }
}

fn digest_excerpts(messages: &[Value], focus_tool_call_id: Option<&str>) -> String {
    // `messages` arrive newest-first (`Order::Desc`), so the first assistant
    // message with text is the session's final answer.
    let final_index = messages.iter().position(|message| {
        message.get("type").and_then(Value::as_str) == Some("assistant")
            && !message_text(message).trim().is_empty()
    });

    let mut out = String::new();
    if let Some(focus_id) = focus_tool_call_id
        && let Some(detail) = focus_tool_detail(messages, focus_id)
    {
        out.push_str(&detail);
        out.push('\n');
    }
    if let Some(index) = final_index {
        let final_text = message_text(&messages[index]);
        out.push_str("FINAL ANSWER (complete):\n");
        push_bounded(
            &mut out,
            final_text.trim(),
            DIGEST_FINAL_ANSWER_BUDGET,
            &format!("…[final answer truncated at {DIGEST_FINAL_ANSWER_BUDGET} chars]"),
        );
        out.push('\n');
    }

    let mut context = String::new();
    let mut omitted = false;
    for (index, message) in messages.iter().enumerate() {
        if Some(index) == final_index {
            continue;
        }
        let mut entry = String::new();
        append_digest_context_entry(&mut entry, message);
        if context.chars().count() + entry.chars().count() > DIGEST_CONTEXT_BUDGET {
            omitted = true;
            break;
        }
        context.push_str(&entry);
    }

    if !context.is_empty() || omitted {
        out.push_str("RECENT CONTEXT (excerpted):\n");
        out.push_str(&context);
        if omitted {
            let _ = writeln!(
                out,
                "…[older messages omitted beyond {DIGEST_CONTEXT_BUDGET} chars]"
            );
        }
    }
    out
}

fn append_digest_context_entry(entry: &mut String, message: &Value) {
    let kind = message.get("type").and_then(Value::as_str).unwrap_or("?");
    match kind {
        "user" | "synthetic" | "peer" => {
            entry.push_str(kind);
            entry.push_str(": ");
            push_bounded(
                entry,
                message_text(message).trim(),
                DIGEST_CONTEXT_MESSAGE_CAP,
                "…[truncated]",
            );
            entry.push('\n');
        }
        "assistant" => {
            let text = message_text(message);
            if !text.trim().is_empty() {
                entry.push_str("assistant: ");
                push_bounded(
                    entry,
                    text.trim(),
                    DIGEST_CONTEXT_ASSISTANT_CAP,
                    "…[truncated]",
                );
                entry.push('\n');
            }
            if let Some(parts) = message.get("content").and_then(Value::as_array) {
                for part in parts {
                    if part.get("type").and_then(Value::as_str) != Some("tool") {
                        continue;
                    }
                    let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
                    let state = part
                        .get("state")
                        .and_then(|state| state.get("status"))
                        .and_then(Value::as_str)
                        .unwrap_or("?");
                    let _ = write!(entry, "tool {name}: {state}");
                    if let Some(summary) =
                        tool_arg_summary(part.get("state").and_then(|s| s.get("input")))
                    {
                        let _ = write!(entry, " ({summary})");
                    }
                    if matches!(state, "error" | "failed")
                        && let Some(err) = tool_error_summary(part.get("state"))
                    {
                        let _ = write!(entry, " — err: {err}");
                    }
                    entry.push('\n');
                }
            }
        }
        "idle" => {
            let outcome = message
                .get("outcome")
                .and_then(Value::as_str)
                .unwrap_or("idle");
            let _ = writeln!(entry, "idle: {outcome}");
        }
        _ => {}
    }
}

/// Appends `text`, cutting it at `limit` characters when it exceeds the budget
/// and marking the cut explicitly.
fn push_bounded(out: &mut String, text: &str, limit: usize, marker: &str) {
    if text.chars().count() <= limit {
        out.push_str(text);
        return;
    }
    out.extend(text.chars().take(limit));
    out.push_str(marker);
}

fn tool_arg_summary(input: Option<&Value>) -> Option<String> {
    let map = input?.as_object()?;
    for key in [
        "path",
        "filePath",
        "pattern",
        "command",
        "session_id",
        "sessionID",
        "agent",
        "to",
        "key",
        "query",
    ] {
        if let Some(val) = map.get(key).and_then(Value::as_str) {
            let trimmed = val.trim();
            if !trimmed.is_empty() {
                let mut out = format!("{key}=");
                push_bounded(&mut out, trimmed, 100, "…");
                return Some(out);
            }
        }
    }
    None
}

fn tool_error_summary(state: Option<&Value>) -> Option<String> {
    let state = state?;
    let msg = state
        .pointer("/error/message")
        .or_else(|| state.pointer("/error/data/message"))
        .or_else(|| state.get("error"))
        .and_then(Value::as_str)?;
    let trimmed = msg.trim();
    if trimmed.is_empty() {
        return None;
    }
    let mut out = String::new();
    push_bounded(&mut out, trimmed, 180, "…");
    Some(out)
}

fn focus_tool_detail(messages: &[Value], target_id: &str) -> Option<String> {
    for message in messages {
        let Some(parts) = message.get("content").and_then(Value::as_array) else {
            continue;
        };
        for part in parts {
            if part.get("type").and_then(Value::as_str) != Some("tool") {
                continue;
            }
            let part_id = part
                .get("id")
                .or_else(|| part.get("callID"))
                .or_else(|| part.get("toolCallId"))
                .and_then(Value::as_str);
            if part_id != Some(target_id) {
                continue;
            }
            let name = part.get("name").and_then(Value::as_str).unwrap_or("tool");
            let state = part.get("state");
            let status = state
                .and_then(|s| s.get("status"))
                .and_then(Value::as_str)
                .unwrap_or("?");
            let mut out = format!("TARGET TOOL CALL ({target_id}, {name}: {status}):\n");
            if let Some(input) = state.and_then(|s| s.get("input"))
                && !input.is_null()
            {
                let serialized = input.to_string();
                out.push_str("input: ");
                push_bounded(&mut out, &serialized, 1_500, "…[truncated]");
                out.push('\n');
            }
            if let Some(err) = tool_error_summary(state) {
                let _ = writeln!(out, "error: {err}");
            }
            if let Some(content) = state
                .and_then(|s| s.get("content"))
                .and_then(Value::as_array)
            {
                let mut body = String::new();
                for item in content {
                    if let Some(text) = item.get("text").and_then(Value::as_str) {
                        if !body.is_empty() {
                            body.push('\n');
                        }
                        body.push_str(text);
                    }
                }
                if !body.trim().is_empty() {
                    out.push_str("output: ");
                    push_bounded(&mut out, body.trim(), 3_000, "…[truncated]");
                    out.push('\n');
                }
            } else if let Some(output) = state.and_then(|s| s.get("output")).and_then(Value::as_str)
                && !output.trim().is_empty()
            {
                out.push_str("output: ");
                push_bounded(&mut out, output.trim(), 3_000, "…[truncated]");
                out.push('\n');
            }
            return Some(out);
        }
    }
    None
}
