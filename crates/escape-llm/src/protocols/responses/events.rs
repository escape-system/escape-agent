use serde_json::Value;

use super::super::json_error;
use super::Decoder;
use crate::event::LlmEvent;
use crate::sse::SseEvent;

impl Decoder {
    #[allow(
        clippy::too_many_lines,
        reason = "single SSE event dispatch table for Responses API"
    )]
    pub(crate) fn event(&mut self, sse: &SseEvent) -> Vec<LlmEvent> {
        if self.done {
            return Vec::new();
        }
        let data = sse.data.trim();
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
                    message: format!("invalid OpenAI Responses stream event: {error}"),
                }];
            }
        };
        let event_type = value
            .get("type")
            .and_then(Value::as_str)
            .or(sse.event.as_deref())
            .unwrap_or("");

        if event_type.is_empty()
            && let Some(message) = json_error(&value)
        {
            return vec![LlmEvent::ProviderError { message }];
        }

        let mut events = Vec::new();
        match event_type {
            "response.created" => {
                if let Some(model) = value
                    .get("response")
                    .and_then(|r| r.get("model"))
                    .and_then(Value::as_str)
                    .and_then(crate::fireworks::sanitize_header_value)
                    && !model.eq_ignore_ascii_case("auto")
                {
                    self.response_model = Some(model);
                }
            }
            "response.output_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let key = self.item_key(&value);
                    if !key.is_empty() {
                        self.text_emitted_items.insert(key);
                    }
                    if !self.text_started {
                        self.text_started = true;
                        events.push(LlmEvent::TextStart);
                    }
                    self.text.push_str(delta);
                    events.push(LlmEvent::TextDelta {
                        delta: delta.to_owned(),
                    });
                }
            }
            "response.output_text.done" => {
                let key = self.item_key(&value);
                if !self.text_started
                    && (key.is_empty() || !self.text_emitted_items.contains(&key))
                    && let Some(text) = value.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    if !key.is_empty() {
                        self.text_emitted_items.insert(key);
                    }
                    self.text_started = true;
                    self.text.push_str(text);
                    events.push(LlmEvent::TextStart);
                    events.push(LlmEvent::TextDelta {
                        delta: text.to_owned(),
                    });
                }
                if self.text_started {
                    self.text_started = false;
                    events.push(LlmEvent::TextEnd {
                        text: std::mem::take(&mut self.text),
                    });
                }
            }
            "response.reasoning_summary_text.delta"
            | "response.reasoning.delta"
            | "response.reasoning_text.delta" => {
                if let Some(delta) = value.get("delta").and_then(Value::as_str)
                    && !delta.is_empty()
                {
                    let key = format!(
                        "{}:{}",
                        self.item_key(&value),
                        value
                            .get("summary_index")
                            .and_then(Value::as_u64)
                            .unwrap_or(0)
                    );
                    self.reasoning_delta_seen.insert(key);
                    events.push(LlmEvent::ReasoningDelta {
                        delta: delta.to_owned(),
                    });
                }
            }
            "response.reasoning_summary_text.done"
            | "response.reasoning.done"
            | "response.reasoning_text.done" => {
                let key = format!(
                    "{}:{}",
                    self.item_key(&value),
                    value
                        .get("summary_index")
                        .and_then(Value::as_u64)
                        .unwrap_or(0)
                );
                if !self.reasoning_delta_seen.contains(&key)
                    && let Some(text) = value.get("text").and_then(Value::as_str)
                    && !text.is_empty()
                {
                    self.reasoning_delta_seen.insert(key);
                    events.push(LlmEvent::ReasoningDelta {
                        delta: text.to_owned(),
                    });
                }
            }
            "response.output_item.added" => {
                if let Some(item) = value.get("item") {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    let item_id = item
                        .get("id")
                        .and_then(Value::as_str)
                        .filter(|s| !s.is_empty())
                        .map(ToOwned::to_owned)
                        .or_else(|| {
                            value
                                .get("output_index")
                                .and_then(Value::as_u64)
                                .map(|idx| format!("out_{idx}"))
                        })
                        .unwrap_or_default();
                    if let Some(idx) = value.get("output_index").and_then(Value::as_u64)
                        && !item_id.is_empty()
                    {
                        self.output_items.insert(idx, item_id.clone());
                    }
                    if item_type == "function_call" {
                        self.register_tool(item_id, item, &mut events);
                    } else if item_type == "message" && self.text_started {
                        self.text_started = false;
                        events.push(LlmEvent::TextEnd {
                            text: std::mem::take(&mut self.text),
                        });
                    }
                }
            }
            "response.function_call_arguments.delta" => {
                let key = self.item_key(&value);
                let delta = value.get("delta").and_then(Value::as_str).unwrap_or("");
                if !key.is_empty()
                    && !delta.is_empty()
                    && let Some(acc) = self.tools.get_mut(&key)
                {
                    acc.args.push_str(delta);
                    events.extend(acc.start_events());
                    events.push(LlmEvent::ToolInputDelta {
                        id: acc.call_id.clone(),
                        delta: delta.to_owned(),
                    });
                }
            }
            "response.function_call_arguments.done" => {
                let key = self.item_key(&value);
                if let Some(acc) = self.tools.get_mut(&key)
                    && !acc.emitted
                {
                    if let Some(final_args) = value.get("arguments").and_then(Value::as_str) {
                        if let Some(suffix) = final_args.strip_prefix(&acc.args) {
                            if !suffix.is_empty() {
                                acc.args.push_str(suffix);
                                events.extend(acc.start_events());
                                events.push(LlmEvent::ToolInputDelta {
                                    id: acc.call_id.clone(),
                                    delta: suffix.to_owned(),
                                });
                            }
                        } else if !final_args.is_empty() {
                            final_args.clone_into(&mut acc.args);
                        }
                    }
                    events.extend(acc.close_events());
                }
            }
            "response.output_item.done" => {
                if let Some(item) = value.get("item") {
                    let item_type = item.get("type").and_then(Value::as_str).unwrap_or("");
                    if item_type == "function_call" {
                        let key = value
                            .get("output_index")
                            .and_then(Value::as_u64)
                            .and_then(|idx| self.output_items.get(&idx).cloned())
                            .or_else(|| {
                                item.get("id")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                            })
                            .or_else(|| {
                                value
                                    .get("output_index")
                                    .and_then(Value::as_u64)
                                    .map(|idx| format!("out_{idx}"))
                            })
                            .unwrap_or_default();
                        self.register_tool(key.clone(), item, &mut events);
                        if let Some(acc) = self.tools.get_mut(&key) {
                            events.extend(acc.close_events());
                        }
                    } else if item_type == "message" {
                        let key = value
                            .get("output_index")
                            .and_then(Value::as_u64)
                            .and_then(|idx| self.output_items.get(&idx).cloned())
                            .or_else(|| {
                                item.get("id")
                                    .and_then(Value::as_str)
                                    .filter(|s| !s.is_empty())
                                    .map(ToOwned::to_owned)
                            })
                            .or_else(|| {
                                value
                                    .get("output_index")
                                    .and_then(Value::as_u64)
                                    .map(|idx| format!("out_{idx}"))
                            })
                            .unwrap_or_default();
                        let already_emitted =
                            !key.is_empty() && self.text_emitted_items.contains(&key);
                        if !self.text_started
                            && !already_emitted
                            && let Some(parts) = item.get("content").and_then(Value::as_array)
                        {
                            let full: String = parts
                                .iter()
                                .filter(|p| {
                                    p.get("type").and_then(Value::as_str) == Some("output_text")
                                })
                                .filter_map(|p| p.get("text").and_then(Value::as_str))
                                .collect();
                            if !full.is_empty() {
                                if !key.is_empty() {
                                    self.text_emitted_items.insert(key);
                                }
                                self.text_started = true;
                                self.text.clone_from(&full);
                                events.push(LlmEvent::TextStart);
                                events.push(LlmEvent::TextDelta { delta: full });
                            }
                        }
                        if self.text_started {
                            self.text_started = false;
                            events.push(LlmEvent::TextEnd {
                                text: std::mem::take(&mut self.text),
                            });
                        }
                    }
                }
            }
            "response.completed" | "response.incomplete" | "response.done" => {
                self.handle_terminal_response(&value, event_type, &mut events);
            }
            "response.failed" | "error" => {
                let err_obj = value
                    .get("response")
                    .and_then(|r| r.get("error"))
                    .or_else(|| value.get("error"));
                let code = value
                    .get("code")
                    .and_then(Value::as_str)
                    .or_else(|| err_obj.and_then(|e| e.get("code")).and_then(Value::as_str));
                let msg = value
                    .get("message")
                    .and_then(Value::as_str)
                    .or_else(|| {
                        err_obj
                            .and_then(|e| e.get("message"))
                            .and_then(Value::as_str)
                    })
                    .or_else(|| err_obj.and_then(Value::as_str));
                let message = match (code, msg) {
                    (Some(c), Some(m)) if !c.is_empty() && !m.is_empty() => format!("{c}: {m}"),
                    (_, Some(m)) if !m.is_empty() => m.to_owned(),
                    (Some(c), _) if !c.is_empty() => c.to_owned(),
                    _ => "Upstream responses error".to_owned(),
                };
                events.push(LlmEvent::ProviderError { message });
            }
            _ => {}
        }
        events
    }
}
