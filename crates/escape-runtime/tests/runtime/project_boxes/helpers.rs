//! Shared helpers for the project-box integration tests: skill fixtures,
//! request inspection and project-box seeding.

use std::fmt::Write as _;
use std::path::Path;

use escape_store::WriteBox;

use crate::support::*;

pub(super) fn write_skill(
    work: &Path,
    id: &str,
    name: &str,
    description: Option<&str>,
    autoinvoke: Option<bool>,
) {
    let directory = work.join(".escape-agent").join("skill").join(id);
    std::fs::create_dir_all(&directory).expect("skill dir");
    let mut content = format!("---\nname: {name}\n");
    if let Some(description) = description {
        let _ = writeln!(content, "description: {description}");
    }
    if let Some(autoinvoke) = autoinvoke {
        let _ = write!(
            content,
            "metadata:\n  escape-agent/autoinvoke: {autoinvoke}\n"
        );
    }
    content.push_str("---\nSkill body.\n");
    std::fs::write(directory.join("SKILL.md"), content).expect("skill file");
}

pub(super) fn request_tool_result(request: &escape_llm::LlmRequest, index: usize) -> String {
    request
        .messages
        .iter()
        .flat_map(|message| message.content.iter())
        .filter_map(|part| match part {
            escape_llm::ContentPart::ToolResult { content, .. } => Some(content.as_str()),
            _ => None,
        })
        .nth(index)
        .unwrap_or_default()
        .to_owned()
}

pub(super) fn request_contains(request: &escape_llm::LlmRequest, needle: &str) -> bool {
    request.system.iter().any(|part| part.contains(needle))
        || request.messages.iter().any(|message| {
            message.content.iter().any(|part| match part {
                escape_llm::ContentPart::Text { text } => text.contains(needle),
                escape_llm::ContentPart::ToolResult { content, .. } => content.contains(needle),
                escape_llm::ContentPart::ToolCall { .. }
                | escape_llm::ContentPart::Image { .. }
                | escape_llm::ContentPart::Document { .. } => false,
            })
        })
}

pub(super) async fn seed_project_box(
    harness: &Harness,
    project_id: &str,
    key: &str,
    description: &str,
    content: &str,
) {
    harness
        .store
        .write_box_scoped(
            WriteBox {
                project_id: Some(project_id.to_owned()),
                scope: Some("project".to_owned()),
                key: key.to_owned(),
                description: Some(description.to_owned()),
                content: content.to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("project box");
}
