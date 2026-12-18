//! Scripted model event builders and request-inspection helpers used by the
//! runtime integration tests.

use std::time::Duration;

use escape_llm::{LlmEvent, LlmRequest, Role, Usage};
use serde_json::Value;

use super::fakes::Script;

pub(crate) fn usage() -> Usage {
    Usage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        total_tokens: Some(15),
        ..Usage::default()
    }
}

pub(crate) fn request_contains(request: &LlmRequest, needle: &str) -> bool {
    request.messages.iter().any(|message| {
        message
            .content
            .iter()
            .filter_map(escape_llm::ContentPart::as_text)
            .any(|text| text.contains(needle))
    })
}

pub(crate) fn text_script(text: &str) -> Script {
    Script::Events(vec![
        LlmEvent::StepStart,
        LlmEvent::TextStart,
        LlmEvent::TextDelta {
            delta: text.to_owned(),
        },
        LlmEvent::TextEnd {
            text: text.to_owned(),
        },
        LlmEvent::Finish {
            reason: "stop".to_owned(),
            usage: usage(),
        },
    ])
}

pub(crate) fn delayed_text_script(text: &str, delay: Duration) -> Script {
    match text_script(text) {
        Script::Events(events) => Script::Delayed { events, delay },
        _ => unreachable!("text_script always returns events"),
    }
}

pub(crate) fn tool_script(call_id: &str, input: Value) -> Script {
    named_tool_script("read", call_id, input)
}

pub(crate) fn named_tool_script(name: &str, call_id: &str, input: Value) -> Script {
    let text = input.to_string();
    Script::Events(vec![
        LlmEvent::StepStart,
        LlmEvent::TextStart,
        LlmEvent::TextDelta {
            delta: "checking".to_owned(),
        },
        LlmEvent::TextEnd {
            text: "checking".to_owned(),
        },
        LlmEvent::ToolInputStart {
            id: call_id.to_owned(),
            name: name.to_owned(),
        },
        LlmEvent::ToolInputDelta {
            id: call_id.to_owned(),
            delta: text.clone(),
        },
        LlmEvent::ToolInputEnd {
            id: call_id.to_owned(),
            text,
        },
        LlmEvent::ToolCall {
            id: call_id.to_owned(),
            name: name.to_owned(),
            input,
        },
        LlmEvent::Finish {
            reason: "tool_calls".to_owned(),
            usage: usage(),
        },
    ])
}

pub(crate) fn request_tool_result(request: &LlmRequest, index: usize) -> String {
    request
        .messages
        .iter()
        .filter(|message| message.role == Role::Tool)
        .filter_map(|message| message.content.first())
        .filter_map(|part| match part {
            escape_llm::ContentPart::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .nth(index)
        .unwrap_or_default()
}
