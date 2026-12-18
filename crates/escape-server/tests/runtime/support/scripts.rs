use escape_llm::{LlmEvent, Usage};
use serde_json::{Value, json};

use super::Script;

pub(crate) fn usage() -> Usage {
    Usage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        total_tokens: Some(15),
        ..Usage::default()
    }
}

pub(crate) fn text_events(text: &str) -> Vec<LlmEvent> {
    vec![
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
    ]
}

pub(crate) fn text_script(text: &str) -> Script {
    Script::Events(text_events(text))
}

pub(crate) fn expectation() -> Value {
    json!({
        "why": "test tool call",
        "expect_seconds": 5,
        "intervene_after_seconds": 7
    })
}

pub(crate) fn tool_events(call_id: &str, name: &str, input: Value) -> Vec<LlmEvent> {
    let text = input.to_string();
    vec![
        LlmEvent::StepStart,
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
    ]
}

pub(crate) fn tool_script(call_id: &str, name: &str, input: Value) -> Script {
    Script::Events(tool_events(call_id, name, input))
}
