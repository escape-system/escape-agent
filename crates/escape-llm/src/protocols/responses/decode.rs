use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use super::super::{
    finish_event, normalize_finish, parse_cost_details, parse_finite_cost, parse_tool_input, u64_at,
};
use crate::event::{LlmEvent, Usage};

#[derive(Debug, Default)]
pub(super) struct ToolAcc {
    pub(super) call_id: String,
    pub(super) name: String,
    pub(super) args: String,
    pub(super) started: bool,
    pub(super) emitted: bool,
}

impl ToolAcc {
    pub(super) fn start_events(&mut self) -> Vec<LlmEvent> {
        if self.started || self.call_id.is_empty() || self.name.is_empty() {
            return Vec::new();
        }
        self.started = true;
        let mut events = vec![LlmEvent::ToolInputStart {
            id: self.call_id.clone(),
            name: self.name.clone(),
        }];
        if !self.args.is_empty() {
            events.push(LlmEvent::ToolInputDelta {
                id: self.call_id.clone(),
                delta: self.args.clone(),
            });
        }
        events
    }

    pub(super) fn close_events(&mut self) -> Vec<LlmEvent> {
        if self.emitted {
            return Vec::new();
        }
        let mut events = self.start_events();
        if self.call_id.is_empty() || self.name.is_empty() {
            return events;
        }
        self.emitted = true;
        let input = parse_tool_input(&self.args, &mut events);
        events.push(LlmEvent::ToolInputEnd {
            id: self.call_id.clone(),
            text: self.args.clone(),
        });
        events.push(LlmEvent::ToolCall {
            id: self.call_id.clone(),
            name: self.name.clone(),
            input,
        });
        events
    }
}

/// `OpenAI` `/responses` streaming state.
#[derive(Debug, Default)]
pub(crate) struct Decoder {
    pub(super) text: String,
    pub(super) text_started: bool,
    pub(super) text_emitted_items: BTreeSet<String>,
    pub(super) output_items: BTreeMap<u64, String>,
    pub(super) tools: BTreeMap<String, ToolAcc>,
    pub(super) tool_order: Vec<String>,
    pub(super) had_tools: bool,
    pub(super) reasoning_delta_seen: BTreeSet<String>,
    pub(super) finish_reason: Option<String>,
    pub(super) response_model: Option<String>,
    pub(super) usage: Usage,
    pub(crate) done: bool,
}

impl Decoder {
    pub(crate) fn had_completion(&self) -> bool {
        self.done || self.finish_reason.is_some()
    }

    pub(crate) fn response_model(&self) -> Option<&str> {
        self.response_model.as_deref()
    }

    pub(super) fn item_key(&self, value: &Value) -> String {
        if let Some(idx) = value.get("output_index").and_then(Value::as_u64)
            && let Some(mapped) = self.output_items.get(&idx)
        {
            return mapped.clone();
        }
        value
            .get("item_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .or_else(|| {
                value
                    .get("output_index")
                    .and_then(Value::as_u64)
                    .map(|idx| format!("out_{idx}"))
            })
            .unwrap_or_default()
    }

    pub(super) fn register_tool(&mut self, key: String, item: &Value, events: &mut Vec<LlmEvent>) {
        if key.is_empty() {
            return;
        }
        let call_id = item
            .get("call_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .or_else(|| {
                item.get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or(&key)
            .to_owned();
        let name = item
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();
        let args = item
            .get("arguments")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_owned();

        let is_new = !self.tools.contains_key(&key);
        if is_new {
            self.tool_order.push(key.clone());
            self.had_tools = true;
        }
        let acc = self.tools.entry(key).or_default();
        if !call_id.is_empty() {
            acc.call_id = call_id;
        }
        if !name.is_empty() {
            acc.name = name;
        }
        if acc.args.is_empty() && !args.is_empty() {
            acc.args = args;
        }
        events.extend(acc.start_events());
    }

    pub(super) fn close_all_tools(&mut self, events: &mut Vec<LlmEvent>) {
        let order = std::mem::take(&mut self.tool_order);
        for key in order {
            if let Some(mut acc) = self.tools.remove(&key) {
                events.extend(acc.close_events());
            }
        }
    }

    pub(super) fn handle_terminal_response(
        &mut self,
        value: &Value,
        event_type: &str,
        events: &mut Vec<LlmEvent>,
    ) {
        if let Some(response) = value.get("response") {
            if let Some(model) = response
                .get("model")
                .and_then(Value::as_str)
                .and_then(crate::fireworks::sanitize_header_value)
                && !model.eq_ignore_ascii_case("auto")
            {
                self.response_model = Some(model);
            }
            if let Some(output) = response.get("output").and_then(Value::as_array) {
                for (index, item) in output.iter().enumerate() {
                    if item.get("type").and_then(Value::as_str) == Some("function_call") {
                        let key = item
                            .get("id")
                            .and_then(Value::as_str)
                            .filter(|s| !s.is_empty())
                            .map(ToOwned::to_owned)
                            .or_else(|| self.output_items.get(&(index as u64)).cloned())
                            .unwrap_or_else(|| format!("out_{index}"));
                        self.register_tool(key.clone(), item, events);
                        if let Some(acc) = self.tools.get_mut(&key) {
                            events.extend(acc.close_events());
                        }
                    }
                }
            }
            if let Some(usage) = response.get("usage") {
                self.usage = map_usage(usage);
            }
            if let Some(reason) = response
                .get("incomplete_details")
                .and_then(|d| d.get("reason"))
                .and_then(Value::as_str)
            {
                self.finish_reason = Some(match reason {
                    "max_output_tokens" => "length".to_owned(),
                    "content_filter" => "content-filter".to_owned(),
                    other => other.to_owned(),
                });
            } else if event_type == "response.incomplete" {
                self.finish_reason = Some("unknown".to_owned());
            }
        }
        self.close_all_tools(events);
        events.extend(self.finish());
    }

    pub(crate) fn finish(&mut self) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        self.done = true;
        let mut events = Vec::new();
        if self.text_started {
            self.text_started = false;
            events.push(LlmEvent::TextEnd {
                text: std::mem::take(&mut self.text),
            });
        }
        self.close_all_tools(&mut events);
        let has_tools = self.had_tools || !self.tools.is_empty();
        events.push(finish_event(
            normalize_finish(self.finish_reason.as_deref(), has_tools),
            std::mem::take(&mut self.usage),
        ));
        events
    }
}

pub(super) fn map_usage(usage: &Value) -> Usage {
    let input = u64_at(usage, &["input_tokens"]);
    let output = u64_at(usage, &["output_tokens"]);
    let cache_read = u64_at(usage, &["input_tokens_details", "cached_tokens"]);
    let cache_write = u64_at(usage, &["input_tokens_details", "cache_write_tokens"]);
    let reasoning = u64_at(usage, &["output_tokens_details", "reasoning_tokens"]);
    let non_cached =
        input.map(|i| i.saturating_sub(cache_read.unwrap_or(0) + cache_write.unwrap_or(0)));
    Usage {
        input_tokens: input,
        output_tokens: output,
        non_cached_input_tokens: non_cached,
        cache_read_input_tokens: cache_read,
        cache_write_input_tokens: cache_write,
        reasoning_tokens: reasoning,
        total_tokens: u64_at(usage, &["total_tokens"])
            .or_else(|| input.zip(output).map(|(i, o)| i + o)),
        cost: parse_finite_cost(usage.get("cost")),
        cost_details: parse_cost_details(usage),
        requests: Some(1),
    }
}
