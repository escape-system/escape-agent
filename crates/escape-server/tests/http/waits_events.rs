//! Scripted LLM event builders shared by the wait HTTP scenarios.

use escape_llm::{LlmEvent, Usage};
use serde_json::Value;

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

pub(crate) fn tool_events(calls: &[(&str, &str, Value)]) -> Vec<LlmEvent> {
    let mut events = vec![LlmEvent::StepStart];
    for (id, name, input) in calls {
        let text = input.to_string();
        events.push(LlmEvent::ToolInputStart {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
        });
        events.push(LlmEvent::ToolInputDelta {
            id: (*id).to_owned(),
            delta: text.clone(),
        });
        events.push(LlmEvent::ToolInputEnd {
            id: (*id).to_owned(),
            text,
        });
        events.push(LlmEvent::ToolCall {
            id: (*id).to_owned(),
            name: (*name).to_owned(),
            input: input.clone(),
        });
    }
    events.push(LlmEvent::Finish {
        reason: "tool_calls".to_owned(),
        usage: usage(),
    });
    events
}
