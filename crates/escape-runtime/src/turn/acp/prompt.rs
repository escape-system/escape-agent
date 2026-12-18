//! Prompt, attachment, and transcript extraction for external harness turns.

use escape_llm::{ContentPart, LlmMessage, Role};
use serde_json::Value;

use crate::prompt;
use crate::runtime::HarnessAttachment;

const MAX_SUMMARY_CHARS: usize = 8_000;

pub(super) fn extract_harness_prompt(
    rows: &[Value],
) -> (String, Vec<HarnessAttachment>, Option<String>) {
    let llm_messages = prompt::messages_from_store(rows);
    let Some(last_user_idx) = llm_messages.iter().rposition(|m| m.role == Role::User) else {
        return ("Continue".to_owned(), Vec::new(), None);
    };
    let (prompt_text, attachments) = extract_user_message(&llm_messages[last_user_idx]);
    let summary = if last_user_idx > 0 {
        format_transcript_summary(&llm_messages[..last_user_idx])
    } else {
        None
    };
    (prompt_text, attachments, summary)
}

fn extract_user_message(message: &LlmMessage) -> (String, Vec<HarnessAttachment>) {
    let mut text_parts = Vec::new();
    let mut attachments = Vec::new();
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
    let prompt_text = if text_parts.is_empty() {
        "Continue".to_owned()
    } else {
        text_parts.join("\n\n")
    };
    (prompt_text, attachments)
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
