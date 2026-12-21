use std::collections::BTreeMap;

use serde_json::Value;

use super::super::{
    ToolAcc, finish_event, json_error, normalize_finish, parse_cost_details, parse_finite_cost,
    u64_at,
};
use crate::event::{LlmEvent, Usage};
use crate::sse::SseEvent;

/// `OpenAI` Chat streaming state.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    text: String,
    text_started: bool,
    tools: BTreeMap<u64, ToolAcc>,
    tool_order: Vec<u64>,
    had_tools: bool,
    finish_reason: Option<String>,
    response_model: Option<String>,
    usage: Usage,
    pub(crate) done: bool,
}

fn tool_json_complete(acc: &ToolAcc) -> bool {
    acc.started
        && !acc.name.is_empty()
        && !acc.args.trim().is_empty()
        && serde_json::from_str::<Value>(acc.args.trim()).is_ok()
}

impl Decoder {
    fn close_completed_prior_tools(&mut self, next_index: u64, events: &mut Vec<LlmEvent>) {
        let ready: Vec<u64> = self
            .tool_order
            .iter()
            .copied()
            .filter(|&prev| {
                prev < next_index && self.tools.get(&prev).is_some_and(tool_json_complete)
            })
            .collect();
        for prev in ready {
            if let Some(tool) = self.tools.remove(&prev) {
                events.extend(tool.close_events());
            }
        }
    }

    fn close_all_open_tools(&mut self, events: &mut Vec<LlmEvent>) {
        for index in self.tool_order.clone() {
            if let Some(tool) = self.tools.remove(&index) {
                events.extend(tool.close_events());
            }
        }
    }

    #[allow(
        clippy::too_many_lines,
        reason = "one state machine handles text, reasoning, and split tool deltas per SSE frame"
    )]
    pub(crate) fn event(&mut self, event: &SseEvent) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        let data = event.data.trim();
        if data.is_empty() || data == "null" || data == ": keepalive" {
            return Vec::new();
        }
        if data == "[DONE]" {
            return self.finish();
        }
        let value: Value = match serde_json::from_str(data) {
            Ok(value) => value,
            Err(error) => {
                return vec![LlmEvent::ProviderError {
                    message: format!("invalid OpenAI stream event: {error}"),
                }];
            }
        };
        if let Some(message) = json_error(&value) {
            return vec![LlmEvent::ProviderError { message }];
        }
        if let Some(model) = value
            .get("model")
            .and_then(Value::as_str)
            .and_then(crate::fireworks::sanitize_header_value)
            && !model.eq_ignore_ascii_case("auto")
        {
            self.response_model = Some(model);
        }
        if let Some(usage) = value.get("usage") {
            self.usage = map_usage(usage);
        }
        let mut events = Vec::new();
        let Some(choice) = value
            .get("choices")
            .and_then(Value::as_array)
            .and_then(|choices| choices.first())
        else {
            return events;
        };
        if choice.get("usage").is_some_and(|usage| !usage.is_null()) {
            self.usage = map_usage(&choice["usage"]);
        }
        let choice_finished = choice
            .get("finish_reason")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Some(reason) = choice_finished {
            self.finish_reason = Some(reason);
        }
        let Some(delta) = choice.get("delta") else {
            if self.finish_reason.is_some() {
                self.close_all_open_tools(&mut events);
            }
            return events;
        };

        if let Some(content) = delta.get("content").and_then(Value::as_str)
            && !content.is_empty()
        {
            if !self.text_started {
                self.text_started = true;
                events.push(LlmEvent::TextStart);
            }
            self.text.push_str(content);
            events.push(LlmEvent::TextDelta {
                delta: content.to_string(),
            });
        }
        let reasoning = ["reasoning_content", "reasoning", "reasoning_text"]
            .iter()
            .find_map(|field| delta.get(*field).and_then(Value::as_str));
        if let Some(reasoning) = reasoning
            && !reasoning.is_empty()
        {
            events.push(LlmEvent::ReasoningDelta {
                delta: reasoning.to_string(),
            });
        }
        if let Some(calls) = delta.get("tool_calls").and_then(Value::as_array) {
            for (position, call) in calls.iter().enumerate() {
                let index = call
                    .get("index")
                    .and_then(Value::as_u64)
                    .unwrap_or(position as u64);
                if !self.tools.contains_key(&index) {
                    self.close_completed_prior_tools(index, &mut events);
                    self.tool_order.push(index);
                    self.had_tools = true;
                }
                let tool = self.tools.entry(index).or_default();
                if let Some(id) = call.get("id").and_then(Value::as_str)
                    && !id.is_empty()
                {
                    tool.id = id.to_string();
                }
                let function = call.get("function");
                if let Some(name) = function
                    .and_then(|function| function.get("name"))
                    .and_then(Value::as_str)
                    && !name.is_empty()
                {
                    tool.name = name.to_string();
                }
                let fragment = function
                    .and_then(|function| function.get("arguments"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let was_started = tool.started;
                if !fragment.is_empty() {
                    tool.args.push_str(fragment);
                }
                if !was_started {
                    events.extend(tool.start_events());
                } else if !fragment.is_empty() {
                    events.push(LlmEvent::ToolInputDelta {
                        id: tool.id.clone(),
                        delta: fragment.to_string(),
                    });
                }
            }
        }
        if self.finish_reason.is_some() {
            self.close_all_open_tools(&mut events);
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
        if self.text_started {
            events.push(LlmEvent::TextEnd {
                text: std::mem::take(&mut self.text),
            });
        }
        let order = std::mem::take(&mut self.tool_order);
        let has_tools = self.had_tools || !self.tools.is_empty();
        for index in order {
            if let Some(tool) = self.tools.remove(&index) {
                events.extend(tool.close_events());
            }
        }
        events.push(finish_event(
            normalize_finish(self.finish_reason.as_deref(), has_tools),
            std::mem::take(&mut self.usage),
        ));
        events
    }
}

pub(crate) fn map_usage(usage: &Value) -> Usage {
    let input = u64_at(usage, &["prompt_tokens"]).or_else(|| u64_at(usage, &["input_tokens"]));
    let output =
        u64_at(usage, &["completion_tokens"]).or_else(|| u64_at(usage, &["output_tokens"]));
    let cache_read = u64_at(usage, &["prompt_tokens_details", "cached_tokens"])
        .or_else(|| u64_at(usage, &["prompt_cache_hit_tokens"]))
        .or_else(|| u64_at(usage, &["cached_tokens"]))
        .or_else(|| u64_at(usage, &["cache_read_input_tokens"]))
        .or_else(|| u64_at(usage, &["input_tokens_details", "cached_tokens"]));
    let cache_write = u64_at(usage, &["prompt_tokens_details", "cache_write_tokens"])
        .or_else(|| u64_at(usage, &["cache_created_input_tokens"]));
    let reasoning = u64_at(usage, &["completion_tokens_details", "reasoning_tokens"])
        .or_else(|| u64_at(usage, &["output_tokens_details", "reasoning_tokens"]));
    let non_cached =
        input.map(|input| input.saturating_sub(cache_read.unwrap_or(0) + cache_write.unwrap_or(0)));
    Usage {
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: reasoning,
        total_tokens: u64_at(usage, &["total_tokens"])
            .or_else(|| input.zip(output).map(|(input, output)| input + output)),
        cost: parse_finite_cost(usage.get("cost")),
        cost_details: parse_cost_details(usage),
        requests: Some(1),
    }
}
