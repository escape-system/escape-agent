use escape_llm::{ContentPart, LlmMessage, Role};
use escape_types::message::{
    AssistantPart, PromptFileAttachment, PromptFileSource, ToolContent, ToolPart, ToolState,
    UserMessage,
};
use serde::Deserialize;
use serde_json::Value;

/// Convert stored wire messages into provider messages.
///
/// The last completed compaction is the context boundary: its summary becomes
/// the first user message and everything before it is dropped, except the
/// retained tail named by `keepID`. Assistant tool calls are replayed with
/// their results so the model sees why a tool ran.
#[must_use]
pub fn messages_from_store(messages: &[Value]) -> Vec<LlmMessage> {
    let boundary = messages.iter().rposition(|message| {
        message_type(message) == Some("compaction") && compaction_completed(message)
    });
    let mut out = Vec::new();
    let mut start = 0;
    if let Some(index) = boundary {
        if let Some(summary) = messages[index].get("summary").and_then(Value::as_str) {
            out.push(LlmMessage::user(summary));
        }
        if let Some(keep_id) = messages[index].get("keepID").and_then(Value::as_str) {
            if let Some(keep) = messages[..index]
                .iter()
                .position(|message| message.get("id").and_then(Value::as_str) == Some(keep_id))
            {
                push_messages(&messages[keep..index], &mut out);
            } else {
                tracing::warn!(
                    keep_id = %keep_id,
                    "compaction keepID not found before boundary; falling back to summary only"
                );
            }
        }
        start = index + 1;
    }
    push_messages(&messages[start..], &mut out);
    out
}

fn is_undelivered_or_cancelled(message: &Value) -> bool {
    let Some(meta) = message.get("metadata") else {
        return false;
    };
    meta.get("delivered").and_then(Value::as_bool) == Some(false)
        || meta.get("cancelled").and_then(Value::as_bool) == Some(true)
}

fn push_messages(messages: &[Value], out: &mut Vec<LlmMessage>) {
    for message in messages {
        if is_undelivered_or_cancelled(message) {
            continue;
        }
        match message_type(message) {
            Some("user") => {
                out.push(LlmMessage::new(Role::User, user_parts(message)));
            }
            // `peer` is the legacy type for subagent-to-peer notes; new peer
            // rows are stored as `synthetic` with `metadata.source="peer"` so
            // the wire message union stays valid. Both spellings render as the
            // same `<peer>` block, so a model sees one stable shape.
            Some("synthetic") if is_peer(message) => {
                if let Some(text) = peer_text(message) {
                    out.push(LlmMessage::user(text));
                }
            }
            Some("synthetic" | "system" | "skill" | "observer") => {
                if let Some(text) = message.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    out.push(LlmMessage::user(text.to_owned()));
                }
            }
            Some("peer") => {
                if let Some(text) = peer_text(message) {
                    out.push(LlmMessage::user(text));
                }
            }
            Some("assistant") => assistant_messages(message, out),
            Some(_) | None => {}
        }
    }
}

/// A synthetic row written by `talk`/`session_write` carries
/// `metadata.source="peer"`; it is a peer note, not a plain notice.
fn is_peer(message: &Value) -> bool {
    message
        .pointer("/metadata/source")
        .and_then(Value::as_str)
        .is_some_and(|source| source == "peer")
}

fn escape_xml_attr(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// Neutralizes case-insensitive `</peer` sequences inside peer bodies so a peer
/// cannot close the framing `<peer>…</peer>` element, while keeping ordinary
/// code/shell text (`a && b`, `Vec<String>`) readable.
fn escape_peer_body(value: &str) -> String {
    let lower = value.to_ascii_lowercase();
    if !lower.contains("</peer") {
        return value.to_owned();
    }
    let mut out = String::with_capacity(value.len() + 8);
    let mut rest_idx = 0;
    while let Some(rel) = lower[rest_idx..].find("</peer") {
        let hit = rest_idx + rel;
        out.push_str(&value[rest_idx..hit]);
        out.push_str("&lt;");
        out.push_str(&value[hit + 1..hit + 6]);
        rest_idx = hit + 6;
    }
    out.push_str(&value[rest_idx..]);
    out
}

/// Renders a peer note as `<peer from=… agent=… kind=… [id=…] [topic=…] [reply_to=…] [request_reply="true"]>text</peer>`.
///
/// `talk` writes the sender on the payload top level; `session_write` only
/// records `metadata.from`, so both are read. Missing or blank fields fall back
/// to the same placeholders the legacy `peer` branch used, keeping the
/// model-visible shape identical across the storage change.
fn peer_text(message: &Value) -> Option<String> {
    use std::fmt::Write as _;

    fn non_empty_str(value: Option<&Value>) -> Option<&str> {
        value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
    }

    let text = message.get("text").and_then(Value::as_str)?;
    if text.is_empty() {
        return None;
    }
    let metadata = message.get("metadata");
    let field = |key: &str| {
        non_empty_str(message.get(key))
            .or_else(|| non_empty_str(metadata.and_then(|meta| meta.get(key))))
            .unwrap_or("?")
    };
    let kind = non_empty_str(message.get("kind"))
        .or_else(|| non_empty_str(metadata.and_then(|meta| meta.get("kind"))))
        .unwrap_or("note");
    let mut out = format!(
        "<peer from=\"{}\" agent=\"{}\" kind=\"{}\"",
        escape_xml_attr(field("from")),
        escape_xml_attr(field("agent")),
        escape_xml_attr(kind)
    );
    if let Some(msg_id) = non_empty_str(metadata.and_then(|meta| meta.get("messageID")))
        .or_else(|| non_empty_str(message.get("id")))
    {
        let _ = write!(out, " id=\"{}\"", escape_xml_attr(msg_id));
    }
    if let Some(topic) = non_empty_str(metadata.and_then(|meta| meta.get("topic"))) {
        let _ = write!(out, " topic=\"{}\"", escape_xml_attr(topic));
    }
    if let Some(reply_to) = non_empty_str(metadata.and_then(|meta| meta.get("replyTo"))) {
        let _ = write!(out, " reply_to=\"{}\"", escape_xml_attr(reply_to));
    }
    if metadata
        .and_then(|meta| meta.get("requestReply"))
        .and_then(Value::as_bool)
        == Some(true)
    {
        out.push_str(" request_reply=\"true\"");
    }
    let safe_body = escape_peer_body(text);
    let _ = write!(out, ">{safe_body}</peer>");
    Some(out)
}

fn user_parts(message: &Value) -> Vec<ContentPart> {
    let mut parts: Vec<ContentPart> = Vec::new();
    match UserMessage::deserialize(message) {
        Ok(user) => {
            if !user.text.is_empty() {
                parts.push(ContentPart::text(user.text));
            }
            if let Some(files) = user.files {
                for file in files {
                    parts.extend(attachment_parts(file));
                }
            }
        }
        Err(error) => {
            tracing::warn!(
                message_id = ?message.get("id").and_then(serde_json::Value::as_str),
                %error,
                "failed to deserialize user message; falling back to raw text"
            );
            if let Some(text) = message.get("text").and_then(Value::as_str)
                && !text.is_empty()
            {
                parts.push(ContentPart::text(text.to_owned()));
            }
        }
    }
    if parts.is_empty() {
        parts.push(ContentPart::text(String::new()));
    }
    parts
}

fn attachment_parts(file: PromptFileAttachment) -> Vec<ContentPart> {
    let PromptFileAttachment {
        data,
        mime,
        source,
        name,
        ..
    } = file;
    let label = name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| match &source {
            PromptFileSource::Uri { uri } => {
                let trimmed = uri.trim();
                (!trimmed.is_empty()).then_some(trimmed)
            }
            PromptFileSource::Inline {} => None,
        })
        .unwrap_or("attachment");
    let cleaned_declared = escape_llm::clean_mime(&mime);
    let display_mime = if cleaned_declared.is_empty() {
        mime.as_str()
    } else {
        cleaned_declared.as_str()
    };
    let trimmed_data = data.trim();
    if trimmed_data.is_empty()
        || matches!(&source, PromptFileSource::Uri { uri } if trimmed_data == uri.trim())
    {
        return vec![ContentPart::text(format!(
            "[file reference unavailable: {label} ({display_mime})]"
        ))];
    }
    match escape_llm::normalize_base64_media(&mime, &data, name.as_deref()) {
        Ok((canonical_mime, normalized)) => {
            if canonical_mime.starts_with("image/") {
                vec![ContentPart::image(canonical_mime, normalized)]
            } else if canonical_mime == "application/pdf" {
                vec![ContentPart::document("application/pdf", normalized, name)]
            } else {
                vec![ContentPart::text(format!(
                    "[attached file: {label} ({canonical_mime}), {} bytes]",
                    normalized.len()
                ))]
            }
        }
        Err(reason) => {
            if matches!(source, PromptFileSource::Uri { .. }) {
                vec![ContentPart::text(format!(
                    "[file reference unavailable: {label} ({display_mime}): {reason}]"
                ))]
            } else {
                vec![ContentPart::text(format!(
                    "[attached file unavailable: {label} ({display_mime}): {reason}]"
                ))]
            }
        }
    }
}

fn is_data_url(data: &str) -> bool {
    let trimmed = data.trim_start();
    trimmed.len() >= 5 && trimmed[..5].eq_ignore_ascii_case("data:")
}

fn strip_data_url_slice(data: &str) -> &str {
    let mut current = data.trim_start();
    while current.len() >= 5 && current[..5].eq_ignore_ascii_case("data:") {
        let Some((_, rest)) = current.split_once(',') else {
            break;
        };
        current = rest.trim_start();
    }
    current
}

fn assistant_messages(message: &Value, out: &mut Vec<LlmMessage>) {
    let Some(content) = message.get("content") else {
        return;
    };
    let parts = match Vec::<AssistantPart>::deserialize(content) {
        Ok(parts) => parts,
        Err(error) => {
            tracing::warn!(
                message_id = ?message.get("id").and_then(serde_json::Value::as_str),
                %error,
                "failed to deserialize assistant content parts; dropping message"
            );
            return;
        }
    };
    let mut calls: Vec<ContentPart> = Vec::new();
    let mut results: Vec<LlmMessage> = Vec::new();
    let mut attachments: Vec<ContentPart> = Vec::new();
    let mut reasoning = String::new();
    for part in parts {
        match part {
            AssistantPart::Text(text) => {
                if !text.text.is_empty() {
                    calls.push(ContentPart::text(text.text));
                }
            }
            // Reasoning is replayed with the assistant turn: DeepSeek-family
            // providers expect their own `reasoning_content` back, and dropping
            // it makes multi-turn tool loops lose the model's train of thought.
            AssistantPart::Reasoning(part) => reasoning.push_str(&part.text),
            AssistantPart::Tool(tool) => {
                let ToolPart {
                    id, name, state, ..
                } = *tool;
                match state {
                    ToolState::Completed { input, content, .. } => {
                        calls.push(ContentPart::tool_call(
                            id.clone(),
                            name.clone(),
                            Value::Object(input),
                        ));
                        results.push(LlmMessage::tool_result(
                            id,
                            Some(name),
                            join_content(&content),
                            false,
                        ));
                        attachments.extend(tool_attachment_parts(&content));
                    }
                    ToolState::Error {
                        input,
                        error,
                        content,
                        ..
                    } => {
                        calls.push(ContentPart::tool_call(
                            id.clone(),
                            name.clone(),
                            Value::Object(input),
                        ));
                        let text = content
                            .as_deref()
                            .map(join_content)
                            .filter(|text| !text.is_empty())
                            .unwrap_or(error.message);
                        results.push(LlmMessage::tool_result(id, Some(name), text, true));
                    }
                    ToolState::Running { input, .. } => {
                        calls.push(ContentPart::tool_call(
                            id.clone(),
                            name.clone(),
                            Value::Object(input),
                        ));
                        results.push(LlmMessage::tool_result(
                            id,
                            Some(name),
                            "Tool execution is still running.",
                            false,
                        ));
                    }
                    ToolState::Streaming { .. } => {}
                }
            }
        }
    }
    if !calls.is_empty() {
        out.push(LlmMessage::new(Role::Assistant, calls).with_reasoning(reasoning));
    }
    out.extend(results);
    if !attachments.is_empty() {
        out.push(LlmMessage::new(Role::User, attachments));
    }
}

fn join_content(content: &[ToolContent]) -> String {
    let mut out = String::new();
    for (index, part) in content.iter().enumerate() {
        if index > 0 {
            out.push('\n');
        }
        match part {
            ToolContent::Text { text } => out.push_str(text),
            ToolContent::File { uri, mime, name } => {
                push_tool_file_summary(&mut out, uri, mime, name.as_deref());
            }
        }
    }
    out
}

fn push_tool_file_summary(out: &mut String, uri: &str, mime: &str, name: Option<&str>) {
    use std::fmt::Write as _;

    if is_data_url(uri) {
        let payload_len = strip_data_url_slice(uri)
            .bytes()
            .filter(|byte| !byte.is_ascii_whitespace())
            .count();
        let approx_bytes = payload_len * 3 / 4;
        match name.filter(|name| !name.is_empty()) {
            Some(name) => {
                let _ = write!(out, "[file {mime} ({name}): {approx_bytes} bytes]");
            }
            None => {
                let _ = write!(out, "[file {mime}: {approx_bytes} bytes]");
            }
        }
    } else {
        let _ = write!(out, "[file {mime}: {uri}]");
    }
}

fn tool_attachment_parts(content: &[ToolContent]) -> Vec<ContentPart> {
    let mut parts = Vec::new();
    for item in content {
        let ToolContent::File { uri, mime, name } = item else {
            continue;
        };
        if !is_data_url(uri) {
            continue;
        }
        let label = name
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .unwrap_or("attachment");
        let cleaned_mime = escape_llm::clean_mime(mime);
        let display_mime = if cleaned_mime.is_empty() {
            mime.as_str()
        } else {
            cleaned_mime.as_str()
        };
        match escape_llm::normalize_base64_media(mime, uri, name.as_deref()) {
            Ok((canonical_mime, data)) => {
                if canonical_mime.starts_with("image/") {
                    parts.push(ContentPart::image(canonical_mime, data));
                } else if canonical_mime == "application/pdf" {
                    parts.push(ContentPart::document("application/pdf", data, name.clone()));
                }
            }
            Err(reason) => {
                parts.push(ContentPart::text(format!(
                    "[tool attachment unavailable: {label} ({display_mime}): {reason}]"
                )));
            }
        }
    }
    parts
}

fn message_type(message: &Value) -> Option<&str> {
    message.get("type").and_then(Value::as_str)
}
