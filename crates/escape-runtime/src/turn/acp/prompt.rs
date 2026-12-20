//! Prompt, attachment, and transcript extraction for external harness turns.

use escape_llm::{ContentPart, LlmMessage, Role};
use serde_json::Value;

use crate::prompt;
use crate::runtime::HarnessAttachment;

const MAX_SUMMARY_CHARS: usize = 8_000;
const MAX_ACP_ATTACHMENTS: usize = 6;
const MAX_ACP_TOTAL_B64_BYTES: usize = 12 * 1024 * 1024;

pub(super) fn extract_harness_prompt(
    rows: &[Value],
) -> (String, Vec<HarnessAttachment>, Option<String>) {
    let llm_messages = prompt::messages_from_store(rows);
    let tail_start = llm_messages
        .iter()
        .rposition(|m| m.role == Role::Assistant)
        .map_or(0, |idx| idx + 1);
    let mut first_user_idx = None;
    let mut text_parts = Vec::new();
    let mut attachments = Vec::new();
    for (idx, message) in llm_messages.iter().enumerate().skip(tail_start) {
        if message.role != Role::User {
            continue;
        }
        first_user_idx.get_or_insert(idx);
        collect_user_message(message, &mut text_parts, &mut attachments);
    }
    let Some(summary_end) = first_user_idx else {
        return (
            "Continue".to_owned(),
            Vec::new(),
            format_transcript_summary(&llm_messages),
        );
    };
    let (attachments, omitted_notes) = bound_acp_attachments(attachments);
    text_parts.extend(omitted_notes);
    let prompt_text = if text_parts.is_empty() {
        "Continue".to_owned()
    } else {
        text_parts.join("\n\n")
    };
    let summary = if summary_end > 0 {
        format_transcript_summary(&llm_messages[..summary_end])
    } else {
        None
    };
    (prompt_text, attachments, summary)
}

fn bound_acp_attachments(
    attachments: Vec<HarnessAttachment>,
) -> (Vec<HarnessAttachment>, Vec<String>) {
    let mut deduped: Vec<HarnessAttachment> = Vec::with_capacity(attachments.len());
    let mut seen: Vec<(String, String)> = Vec::new();
    for att in attachments {
        let key = (att.mime_type.clone(), att.data.clone());
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        deduped.push(att);
    }
    let mut keep_flags = vec![false; deduped.len()];
    let mut kept_count = 0usize;
    let mut kept_b64 = 0usize;
    for (idx, att) in deduped.iter().enumerate().rev() {
        let len = att.data.len();
        if kept_count < MAX_ACP_ATTACHMENTS
            && kept_b64.saturating_add(len) <= MAX_ACP_TOTAL_B64_BYTES
        {
            keep_flags[idx] = true;
            kept_count += 1;
            kept_b64 = kept_b64.saturating_add(len);
        }
    }
    let mut kept = Vec::with_capacity(kept_count);
    let mut notes = Vec::new();
    for (att, keep) in deduped.into_iter().zip(keep_flags) {
        if keep {
            kept.push(att);
        } else {
            let approx_bytes = att.data.len() * 3 / 4;
            let name = att
                .filename
                .as_deref()
                .map(|n| format!(" ({n})"))
                .unwrap_or_default();
            notes.push(format!(
                "[omitted {} attachment{name} ({approx_bytes} bytes) to stay within ACP frame limit]",
                att.mime_type
            ));
        }
    }
    (kept, notes)
}

fn collect_user_message(
    message: &LlmMessage,
    text_parts: &mut Vec<String>,
    attachments: &mut Vec<HarnessAttachment>,
) {
    for part in &message.content {
        match part {
            ContentPart::Text { text } => {
                if !text.trim().is_empty() {
                    text_parts.push(text.clone());
                }
            }
            ContentPart::Image { media_type, data } => attachments.push(HarnessAttachment {
                data: data.clone(),
                mime_type: media_type.clone(),
                filename: None,
            }),
            ContentPart::Document {
                media_type,
                data,
                filename,
            } => attachments.push(HarnessAttachment {
                data: data.clone(),
                mime_type: media_type.clone(),
                filename: filename.clone(),
            }),
            ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
        }
    }
}

pub(in crate::turn) fn format_transcript_summary(history: &[LlmMessage]) -> Option<String> {
    let mut lines = Vec::new();
    for msg in history {
        let role = match msg.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
            Role::Tool => continue,
        };
        let mut text = String::new();
        for part in &msg.content {
            if let ContentPart::Text { text: chunk } = part {
                if !text.is_empty() {
                    text.push(' ');
                }
                text.push_str(chunk.trim());
            }
        }
        if !text.is_empty() {
            lines.push(format!("[{role}]: {text}"));
        }
    }
    if lines.is_empty() {
        return None;
    }
    let joined = lines.join("\n");
    if joined.chars().count() <= MAX_SUMMARY_CHARS {
        return Some(joined);
    }
    let keep = MAX_SUMMARY_CHARS.saturating_sub(4);
    let tail: String = joined
        .chars()
        .rev()
        .take(keep)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    Some(format!("...\n{tail}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn extract_harness_prompt_preserves_user_text_and_attachments_with_trailing_tool_images() {
        let jpeg_b64 = "/9j/4AAQSkZJRg==";
        let png_b64 = "iVBORw0KGgo=";
        let rows = vec![
            json!({
                "id": "msg_u0",
                "type": "user",
                "time": {"created": 1},
                "text": "earlier ask"
            }),
            json!({
                "id": "msg_a0",
                "type": "assistant",
                "content": [
                    {"type": "text", "text": "earlier answer"}
                ]
            }),
            json!({
                "id": "msg_u1",
                "type": "user",
                "time": {"created": 2},
                "text": "compare both screenshots",
                "files": [
                    {
                        "name": "user.jpg",
                        "mime": "image/jpeg",
                        "data": jpeg_b64,
                        "source": {"type": "inline"}
                    }
                ]
            }),
            // Trailing image-only user row (same shape as a lifted tool image
            // emitted after the last assistant turn).
            json!({
                "id": "msg_u2",
                "type": "user",
                "time": {"created": 3},
                "text": "",
                "files": [
                    {
                        "name": "lifted.png",
                        "mime": "image/png",
                        "data": png_b64,
                        "source": {"type": "inline"}
                    }
                ]
            }),
        ];
        let (prompt_text, attachments, summary) = extract_harness_prompt(&rows);
        assert_eq!(prompt_text, "compare both screenshots");
        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].mime_type, "image/jpeg");
        assert_eq!(attachments[0].data, jpeg_b64);
        assert_eq!(attachments[1].mime_type, "image/png");
        assert_eq!(attachments[1].data, png_b64);
        assert_eq!(
            summary.as_deref(),
            Some("[user]: earlier ask\n[assistant]: earlier answer")
        );
    }

    #[test]
    fn extract_harness_prompt_collects_lifted_read_image_before_user_followup() {
        let jpeg_b64 = "/9j/4AAQSkZJRg==";
        let png_b64 = "iVBORw0KGgo=";
        let rows = vec![
            json!({
                "id": "msg_u0",
                "type": "user",
                "time": {"created": 1},
                "text": "open shot.png"
            }),
            json!({
                "id": "msg_a0",
                "type": "assistant",
                "content": [
                    {
                        "type": "tool",
                        "id": "call_read_1",
                        "name": "read",
                        "time": {"created": 2},
                        "state": {
                            "status": "completed",
                            "input": {"filePath": "shot.png"},
                            "content": [
                                {
                                    "type": "file",
                                    "uri": format!("data:image/png;base64,{png_b64}"),
                                    "mime": "image/png",
                                    "name": "shot.png"
                                }
                            ]
                        }
                    }
                ]
            }),
            json!({
                "id": "msg_u1",
                "type": "user",
                "time": {"created": 3},
                "text": "what differs from this one?",
                "files": [
                    {
                        "name": "ref.jpg",
                        "mime": "image/jpeg",
                        "data": jpeg_b64,
                        "source": {"type": "inline"}
                    }
                ]
            }),
        ];
        let (prompt_text, attachments, summary) = extract_harness_prompt(&rows);
        assert_eq!(prompt_text, "what differs from this one?");
        assert_eq!(attachments.len(), 2);
        assert_eq!(attachments[0].mime_type, "image/png");
        assert_eq!(attachments[0].data, png_b64);
        assert_eq!(attachments[1].mime_type, "image/jpeg");
        assert_eq!(attachments[1].data, jpeg_b64);
        assert_eq!(summary.as_deref(), Some("[user]: open shot.png"));
    }

    #[test]
    fn extract_harness_prompt_without_trailing_user_summarizes_history() {
        let rows = vec![
            json!({"id": "msg_u0", "type": "user", "time": {"created": 1}, "text": "hello"}),
            json!({
                "id": "msg_a0",
                "type": "assistant",
                "content": [{"type": "text", "text": "hi"}]
            }),
        ];
        let (prompt_text, attachments, summary) = extract_harness_prompt(&rows);
        assert_eq!(prompt_text, "Continue");
        assert!(attachments.is_empty());
        assert_eq!(summary.as_deref(), Some("[user]: hello\n[assistant]: hi"));
    }

    #[test]
    fn bound_acp_attachments_deduplicates_and_caps_count_and_bytes() {
        let mut list: Vec<HarnessAttachment> = (0..8)
            .map(|i| HarnessAttachment {
                mime_type: "image/png".to_owned(),
                data: format!("DATA_{i}"),
                filename: Some(format!("shot_{i}.png")),
            })
            .collect();
        // Add duplicate of the newest item.
        list.push(list[7].clone());
        let (kept, notes) = bound_acp_attachments(list);
        assert_eq!(kept.len(), MAX_ACP_ATTACHMENTS);
        assert_eq!(kept[0].filename.as_deref(), Some("shot_2.png"));
        assert_eq!(kept[5].filename.as_deref(), Some("shot_7.png"));
        assert_eq!(notes.len(), 2);
        assert!(notes[0].contains("shot_0.png"));
        assert!(notes[1].contains("shot_1.png"));
    }
}
