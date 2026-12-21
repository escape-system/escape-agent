use std::collections::BTreeMap;

use serde_json::Value;

use super::super::{
    ToolAcc, finish_event, normalize_finish, parse_cost_details, parse_finite_cost, u64_at,
};
use crate::event::{LlmEvent, Usage};
use crate::sse::SseEvent;

#[derive(Debug, Default)]
struct TextBlock {
    text: String,
    started: bool,
}

/// Anthropic Messages streaming state.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    text: BTreeMap<u64, TextBlock>,
    tools: BTreeMap<u64, ToolAcc>,
    tool_calls: u64,
    usage: Usage,
    finish_reason: Option<String>,
    response_model: Option<String>,
    pub(crate) done: bool,
}

impl Decoder {
    #[allow(
        clippy::too_many_lines,
        reason = "Anthropic content-block lifecycle is one state machine"
    )]
    pub(crate) fn event(&mut self, event: &SseEvent) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        let data = event.data.trim();
        if data.is_empty() || data == "null" || data == "[DONE]" || data == ": keepalive" {
            return Vec::new();
        }
        let value: Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(error) => {
                return vec![LlmEvent::ProviderError {
                    message: format!("invalid Anthropic stream event: {error}"),
                }];
            }
        };
        let kind = value
            .get("type")
            .and_then(Value::as_str)
            .or(event.event.as_deref())
            .unwrap_or_default();
        let mut events = Vec::new();
        match kind {
            "message_start" => {
                if let Some(message) = value.get("message") {
                    if let Some(model) = message
                        .get("model")
                        .and_then(Value::as_str)
                        .and_then(crate::fireworks::sanitize_header_value)
                        && !model.eq_ignore_ascii_case("auto")
                    {
                        self.response_model = Some(model);
                    }
                    if let Some(usage) = message.get("usage") {
                        self.merge_usage(usage);
                    }
                }
            }
            "content_block_start" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(block) = value.get("content_block") else {
                    return events;
                };
                match block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text" => {
                        let block_entry = self.text.entry(index).or_default();
                        let text = block.get("text").and_then(Value::as_str).unwrap_or("");
                        if !block_entry.started {
                            block_entry.started = true;
                            events.push(LlmEvent::TextStart);
                        }
                        if !text.is_empty() {
                            block_entry.text.push_str(text);
                            events.push(LlmEvent::TextDelta {
                                delta: text.to_string(),
                            });
                        }
                    }
                    "tool_use" | "server_tool_use" => {
                        let id = block.get("id").and_then(Value::as_str).unwrap_or("");
                        let name = block.get("name").and_then(Value::as_str).unwrap_or("");
                        let mut tool = ToolAcc {
                            id: id.to_string(),
                            name: name.to_string(),
                            args: String::new(),
                            started: false,
                        };
                        if let Some(input) = block.get("input")
                            && !input.is_null()
                            && (!input.is_object()
                                || input.as_object().is_some_and(|input| !input.is_empty()))
                        {
                            tool.args = input.to_string();
                        }
                        events.extend(tool.start_events());
                        self.tools.insert(index, tool);
                    }
                    "thinking" => {
                        if let Some(text) = block.get("thinking").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            events.push(LlmEvent::ReasoningDelta {
                                delta: text.to_string(),
                            });
                        }
                    }
                    _ => {}
                }
            }
            "content_block_delta" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                let Some(delta) = value.get("delta") else {
                    return events;
                };
                match delta
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                {
                    "text_delta" => {
                        let text = delta.get("text").and_then(Value::as_str).unwrap_or("");
                        if !text.is_empty() {
                            let block = self.text.entry(index).or_default();
                            if !block.started {
                                block.started = true;
                                events.push(LlmEvent::TextStart);
                            }
                            block.text.push_str(text);
                            events.push(LlmEvent::TextDelta {
                                delta: text.to_string(),
                            });
                        }
                    }
                    "thinking_delta" => {
                        if let Some(text) = delta.get("thinking").and_then(Value::as_str)
                            && !text.is_empty()
                        {
                            events.push(LlmEvent::ReasoningDelta {
                                delta: text.to_string(),
                            });
                        }
                    }
                    "input_json_delta" => {
                        let fragment = delta
                            .get("partial_json")
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if !fragment.is_empty()
                            && let Some(tool) = self.tools.get_mut(&index)
                        {
                            tool.args.push_str(fragment);
                            if tool.started {
                                events.push(LlmEvent::ToolInputDelta {
                                    id: tool.id.clone(),
                                    delta: fragment.to_string(),
                                });
                            } else {
                                events.extend(tool.start_events());
                            }
                        }
                    }
                    _ => {}
                }
            }
            "content_block_stop" => {
                let index = value.get("index").and_then(Value::as_u64).unwrap_or(0);
                if let Some(block) = self.text.remove(&index)
                    && block.started
                {
                    events.push(LlmEvent::TextEnd { text: block.text });
                }
                if let Some(tool) = self.tools.remove(&index) {
                    if tool.ready() {
                        self.tool_calls += 1;
                    }
                    events.extend(tool.close_events());
                }
            }
            "message_delta" => {
                if let Some(reason) = value
                    .get("delta")
                    .and_then(|delta| delta.get("stop_reason"))
                    .and_then(Value::as_str)
                {
                    self.finish_reason = Some(reason.to_string());
                }
                if let Some(usage) = value.get("usage") {
                    self.merge_usage(usage);
                }
            }
            "message_stop" => return self.finish(),
            "error" => {
                events.push(LlmEvent::ProviderError {
                    message: error_message(&value),
                });
            }
            _ => {}
        }
        events
    }

    pub(crate) fn had_completion(&self) -> bool {
        self.done || self.finish_reason.is_some()
    }

    pub(crate) fn response_model(&self) -> Option<&str> {
        self.response_model.as_deref()
    }

    pub(crate) fn finish(&mut self) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        let mut events = Vec::new();
        let text = std::mem::take(&mut self.text);
        for (_, block) in text {
            if block.started {
                events.push(LlmEvent::TextEnd { text: block.text });
            }
        }
        let tools = std::mem::take(&mut self.tools);
        let had_open_tools = !tools.is_empty();
        for (_, tool) in tools {
            if tool.ready() {
                self.tool_calls += 1;
            }
            events.extend(tool.close_events());
        }
        let has_tools = self.tool_calls > 0 || had_open_tools;
        events.push(finish_event(
            normalize_finish(self.finish_reason.as_deref(), has_tools),
            std::mem::take(&mut self.usage),
        ));
        events
    }

    fn merge_usage(&mut self, usage: &Value) {
        let non_cached = u64_at(usage, &["input_tokens"]);
        let cache_read = u64_at(usage, &["cache_read_input_tokens"]);
        let cache_write = u64_at(usage, &["cache_creation_input_tokens"]);
        let output = u64_at(usage, &["output_tokens"]);
        let reasoning = u64_at(usage, &["output_tokens_details", "thinking_tokens"]);
        if non_cached.is_some() {
            self.usage.non_cached_input_tokens = non_cached;
        }
        if cache_read.is_some() {
            self.usage.cache_read_input_tokens = cache_read;
        }
        if cache_write.is_some() {
            self.usage.cache_write_input_tokens = cache_write;
        }
        if output.is_some() {
            self.usage.output_tokens = output;
        }
        if reasoning.is_some() {
            self.usage.reasoning_tokens = reasoning;
        }
        if let Some(cost) = parse_finite_cost(usage.get("cost")) {
            self.usage.cost = Some(cost);
        }
        if let Some(details) = parse_cost_details(usage) {
            self.usage.cost_details = Some(details);
        }
        let input = self.usage.non_cached_input_tokens.unwrap_or(0)
            + self.usage.cache_read_input_tokens.unwrap_or(0)
            + self.usage.cache_write_input_tokens.unwrap_or(0);
        self.usage.input_tokens = Some(input);
        self.usage.total_tokens = Some(input + self.usage.output_tokens.unwrap_or(0));
        self.usage.requests = Some(1);
    }
}

fn error_message(value: &Value) -> String {
    if let Some(error) = value.get("error") {
        let kind = error.get("type").and_then(Value::as_str);
        let message = error.get("message").and_then(Value::as_str);
        return match (kind, message) {
            (Some(kind), Some(message)) => format!("{kind}: {message}"),
            (_, Some(message)) => message.to_string(),
            (Some(kind), None) => kind.to_string(),
            (None, None) => error.to_string(),
        };
    }
    "Anthropic stream error".to_string()
}
