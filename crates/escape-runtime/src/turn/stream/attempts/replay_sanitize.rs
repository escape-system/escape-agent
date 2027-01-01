
fn forwarded_provider_targets(
    setting: Option<&serde_json::Value>,
) -> Vec<(&'static str, &'static str)> {
    let Some(setting) = setting else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut push_name = |name: &str| match name.trim().to_ascii_lowercase().as_str() {
        "anthropic" if !out.iter().any(|(p, _)| *p == "anthropic") => {
            out.push(("anthropic", "x-anthropic-api-key"));
        }
        "openai" if !out.iter().any(|(p, _)| *p == "openai") => {
            out.push(("openai", "x-openai-api-key"));
        }
        _ => {}
    };
    match setting {
        serde_json::Value::Bool(true) => {
            push_name("anthropic");
            push_name("openai");
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if let Some(name) = item.as_str() {
                    push_name(name);
                }
            }
        }
        _ => {}
    }
    out
}

fn omitted_media_marker(part: &ContentPart, is_recent_tail: bool) -> Option<ContentPart> {
    let (media_type, b64_len, filename) = match part {
        ContentPart::Image { media_type, data } => (media_type.as_str(), data.len(), None),
        ContentPart::Document {
            media_type,
            data,
            filename,
        } => (
            media_type.as_str(),
            data.len(),
            filename
                .as_deref()
                .map(str::trim)
                .filter(|name| !name.is_empty()),
        ),
        _ => return None,
    };
    let approx_bytes = b64_len * 3 / 4;
    let reason = if is_recent_tail && b64_len > MAX_REPLAY_MEDIA_B64_BYTES {
        "exceeds single-request media budget (8 MiB base64)"
    } else {
        "omitted earlier to fit request body limit"
    };
    let text = match filename {
        Some(name) => {
            format!("[omitted {media_type} attachment ({name}, {approx_bytes} bytes): {reason}]")
        }
        None => format!("[omitted {media_type} attachment ({approx_bytes} bytes): {reason}]"),
    };
    Some(ContentPart::text(text))
}

/// Cap historical base64 media replayed in outbound HTTP requests, keeping the
/// newest attachments that fit within [`MAX_REPLAY_MEDIA_PARTS`] and
/// [`MAX_REPLAY_MEDIA_B64_BYTES`]. Evicted parts are replaced with a concise
/// text marker so the conversation stays coherent without losing context.
pub(in crate::turn) fn cap_replay_media(messages: Vec<LlmMessage>) -> Vec<LlmMessage> {
    let mut total_parts = 0usize;
    let mut total_b64 = 0usize;
    for msg in &messages {
        for part in &msg.content {
            match part {
                ContentPart::Image { data, .. } | ContentPart::Document { data, .. } => {
                    total_parts += 1;
                    total_b64 = total_b64.saturating_add(data.len());
                }
                _ => {}
            }
        }
    }
    if total_parts <= MAX_REPLAY_MEDIA_PARTS && total_b64 <= MAX_REPLAY_MEDIA_B64_BYTES {
        return messages;
    }

    let mut kept_parts = 0usize;
    let mut kept_b64 = 0usize;
    let mut keep_flags: Vec<Vec<bool>> = messages
        .iter()
        .map(|msg| vec![true; msg.content.len()])
        .collect();
    for (mi, msg) in messages.iter().enumerate().rev() {
        for (pi, part) in msg.content.iter().enumerate().rev() {
            let len = match part {
                ContentPart::Image { data, .. } | ContentPart::Document { data, .. } => data.len(),
                _ => continue,
            };
            if kept_parts < MAX_REPLAY_MEDIA_PARTS
                && kept_b64.saturating_add(len) <= MAX_REPLAY_MEDIA_B64_BYTES
            {
                kept_parts += 1;
                kept_b64 = kept_b64.saturating_add(len);
            } else {
                keep_flags[mi][pi] = false;
            }
        }
    }

    let last_assistant_idx = messages
        .iter()
        .rposition(|m| m.role == escape_llm::Role::Assistant);
    let mut omitted_count = 0usize;
    let out: Vec<LlmMessage> = messages
        .into_iter()
        .enumerate()
        .zip(keep_flags)
        .map(|((mi, mut msg), flags)| {
            let is_recent_tail = last_assistant_idx.is_none_or(|idx| mi > idx);
            for (part, keep) in msg.content.iter_mut().zip(flags) {
                if !keep && let Some(replacement) = omitted_media_marker(part, is_recent_tail) {
                    omitted_count += 1;
                    *part = replacement;
                }
            }
            msg
        })
        .collect();
    if omitted_count > 0 {
        tracing::warn!(
            total_parts,
            total_b64,
            kept_parts,
            kept_b64,
            omitted_count,
            "trimmed media attachments to fit outbound HTTP request body budget"
        );
    }
    out
}

const MIN_PRUNABLE_READ_CHARS: usize = 512;

type ReadWindowKey = (String, Option<u64>, Option<u64>);

struct ReadOccurrence {
    msg_idx: usize,
    part_idx: usize,
    path: String,
    key: ReadWindowKey,
}

fn read_window_key(input: &serde_json::Value) -> Option<ReadWindowKey> {
    let path = input
        .get("path")
        .or_else(|| input.get("file_path"))
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|p| !p.is_empty())?;
    let offset = input.get("offset").and_then(serde_json::Value::as_u64);
    let limit = input.get("limit").and_then(serde_json::Value::as_u64);
    Some((path.to_owned(), offset, limit))
}

/// Losslessly replaces earlier duplicate `read` tool results for the exact same
/// `(path, offset, limit)` window with a concise pointer when a newer read of
/// the same window already appears later in the conversation.
///
/// Only non-error results larger than [`MIN_PRUNABLE_READ_CHARS`] are pruned,
/// and the newest read of each window is always kept verbatim.
pub(in crate::turn) fn prune_superseded_file_reads(
    mut messages: Vec<LlmMessage>,
) -> Vec<LlmMessage> {
    use std::collections::HashMap;

    let mut call_keys: HashMap<String, ReadWindowKey> = HashMap::new();
    let mut latest_result: HashMap<ReadWindowKey, usize> = HashMap::new();
    let mut occurrences: Vec<ReadOccurrence> = Vec::new();

    for (mi, msg) in messages.iter().enumerate() {
        for (pi, part) in msg.content.iter().enumerate() {
            match part {
                ContentPart::ToolCall { id, name, input }
                    if name == "read" || name == "view_file" =>
                {
                    if let Some(key) = read_window_key(input) {
                        call_keys.insert(id.clone(), key);
                    }
                }
                ContentPart::ToolResult {
                    tool_call_id,
                    content,
                    is_error,
                    ..
                } if !*is_error && content.len() > MIN_PRUNABLE_READ_CHARS => {
                    if let Some(key) = call_keys.get(tool_call_id).cloned() {
                        let idx = occurrences.len();
                        latest_result.insert(key.clone(), idx);
                        occurrences.push(ReadOccurrence {
                            msg_idx: mi,
                            part_idx: pi,
                            path: key.0.clone(),
                            key,
                        });
                    }
                }
                _ => {}
            }
        }
    }

    let mut pruned_count = 0usize;
    let mut saved_chars = 0usize;
    for (occ_idx, occ) in occurrences.into_iter().enumerate() {
        if latest_result.get(&occ.key).copied() == Some(occ_idx) {
            continue;
        }
        if let ContentPart::ToolResult { content, .. } =
            &mut messages[occ.msg_idx].content[occ.part_idx]
        {
            let original = content.len();
            saved_chars = saved_chars.saturating_add(original);
            *content = format!(
                "[superseded earlier read of `{}` ({original} chars): a newer read of this exact window appears later in this conversation]",
                occ.path
            );
            pruned_count += 1;
        }
    }
    if pruned_count > 0 {
        tracing::debug!(
            pruned_count,
            saved_chars,
            "pruned superseded duplicate file read results from outbound request"
        );
    }
    messages
}

/// Replace media parts whose input modality is unsupported by `model` with a
/// concise text marker so historical attachments (or lifted tool images after a
/// model switch) never poison subsequent requests.
pub(in crate::turn) fn downgrade_unsupported_modalities(
    model: &escape_llm::ResolvedModel,
    messages: Vec<LlmMessage>,
) -> Vec<LlmMessage> {
    let inputs = &model.model.capabilities.input;
    if inputs.is_empty() || escape_llm::model_supports_request_modalities(model, &messages) {
        return messages;
    }
    let has = |kind: &str| inputs.iter().any(|entry| entry.eq_ignore_ascii_case(kind));
    messages
        .into_iter()
        .map(|mut message| {
            for part in &mut message.content {
                let replacement = match part {
                    ContentPart::Image { media_type, .. } => {
                        let needed = media_type
                            .split('/')
                            .next()
                            .unwrap_or(media_type.as_str())
                            .to_ascii_lowercase();
                        let supported = match needed.as_str() {
                            "image" => has("image"),
                            "audio" => has("audio"),
                            "video" => has("video"),
                            _ => true,
                        };
                        (!supported).then(|| {
                            ContentPart::text(format!(
                                "[omitted {media_type} attachment: model does not support {needed} input]"
                            ))
                        })
                    }
                    ContentPart::Document {
                        media_type,
                        filename,
                        ..
                    } => {
                        let needed = if escape_llm::clean_mime(media_type) == "application/pdf" {
                            "pdf".to_owned()
                        } else {
                            media_type
                                .split('/')
                                .next()
                                .unwrap_or(media_type.as_str())
                                .to_ascii_lowercase()
                        };
                        let supported = match needed.as_str() {
                            "pdf" => has("pdf") || has("document"),
                            "image" => has("image"),
                            "audio" => has("audio"),
                            "video" => has("video"),
                            _ => true,
                        };
                        (!supported).then(|| {
                            match filename
                                .as_deref()
                                .map(str::trim)
                                .filter(|name| !name.is_empty())
                            {
                                Some(name) => ContentPart::text(format!(
                                    "[omitted {media_type} attachment ({name}): model does not support {needed} input]"
                                )),
                                None => ContentPart::text(format!(
                                    "[omitted {media_type} attachment: model does not support {needed} input]"
                                )),
                            }
                        })
                    }
                    ContentPart::Text { .. }
                    | ContentPart::ToolCall { .. }
                    | ContentPart::ToolResult { .. } => None,
                };
                if let Some(text_part) = replacement {
                    *part = text_part;
                }
            }
            message
        })
        .collect()
}
