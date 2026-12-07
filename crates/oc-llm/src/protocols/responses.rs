//! `OpenAI` `/responses` protocol.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};

use super::{
    WireRequest, apply_body_overlays, clamp_thinking_level_str, data_url, finish_event, json_error,
    normalize_finish, parse_tool_input, u64_at,
};
use crate::event::{ContentPart, LlmEvent, LlmMessage, LlmRequest, Role, Usage};
use crate::sse::SseEvent;

pub(crate) fn request(request: &LlmRequest) -> WireRequest {
    let model = &request.model;
    let settings = model.settings();

    let mut input = Vec::new();
    if !request.system.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "developer",
            "content": request.system.join("\n\n"),
        }));
    }
    for message in &request.messages {
        push_message(&mut input, message);
    }

    let mut body = Map::new();
    body.insert("model".to_owned(), json!(model.model_id()));
    body.insert("input".to_owned(), Value::Array(input));
    body.insert("stream".to_owned(), json!(true));

    let store = request
        .options
        .store
        .or_else(|| settings.get("store").and_then(Value::as_bool))
        .unwrap_or(false);
    body.insert("store".to_owned(), json!(store));

    if !request.tools.is_empty() {
        let tools: Vec<Value> = request
            .tools
            .iter()
            .map(|tool| {
                json!({
                    "type": "function",
                    "name": tool.name,
                    "description": tool.description,
                    "parameters": tool.input_schema,
                })
            })
            .collect();
        body.insert("tools".to_owned(), Value::Array(tools));
        if let Some(choice) = &request.options.tool_choice {
            body.insert("tool_choice".to_owned(), tool_choice(choice));
        }
    }

    if let Some(max_tokens) = request.options.max_output_tokens {
        body.insert("max_output_tokens".to_owned(), json!(max_tokens));
    }
    if model.model.capabilities.temperature != Some(false)
        && let Some(temperature) = request.options.temperature
    {
        body.insert("temperature".to_owned(), json!(temperature));
    }
    if let Some(top_p) = request.options.top_p {
        body.insert("top_p".to_owned(), json!(top_p));
    }
    if let Some(cache_key) = &request.options.cache_key
        && !cache_key.is_empty()
        && (model.provider.id == "openai"
            || settings
                .get("promptCacheKey")
                .and_then(Value::as_bool)
                .unwrap_or(false))
    {
        body.insert("prompt_cache_key".to_owned(), json!(cache_key));
    }

    let mut reasoning = Map::new();
    if let Some(effort) = settings.get("reasoningEffort").and_then(Value::as_str) {
        let clamped = request.options.thinking_cap.as_deref().map_or_else(
            || effort.to_owned(),
            |cap| clamp_thinking_level_str(effort, cap),
        );
        reasoning.insert("effort".to_owned(), json!(clamped));
    }
    if let Some(summary) = settings.get("reasoningSummary").and_then(Value::as_str) {
        reasoning.insert("summary".to_owned(), json!(summary));
    }
    if !reasoning.is_empty() {
        body.insert("reasoning".to_owned(), Value::Object(reasoning));
    }

    if let Some(include) = settings.get("include").and_then(Value::as_array)
        && !include.is_empty()
    {
        body.insert("include".to_owned(), Value::Array(include.clone()));
    } else if body.contains_key("reasoning") {
        body.insert("include".to_owned(), json!(["reasoning.encrypted_content"]));
    }

    let mut value = Value::Object(body);
    apply_body_overlays(&mut value, model);

    WireRequest {
        path: "/responses".to_owned(),
        body: value,
    }
}

fn tool_choice(choice: &str) -> Value {
    match choice {
        "auto" | "none" | "required" => json!(choice),
        name => json!({"type": "function", "name": name}),
    }
}

fn push_message(input: &mut Vec<Value>, message: &LlmMessage) {
    match message.role {
        Role::System => {
            let text = message
                .content
                .iter()
                .filter_map(|part| match part {
                    ContentPart::Text { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect::<Vec<_>>()
                .join("\n");
            if !text.is_empty() {
                input.push(json!({
                    "type": "message",
                    "role": "developer",
                    "content": text,
                }));
            }
        }
        Role::User => push_user_message(input, &message.content),
        Role::Assistant => push_assistant_message(input, &message.content),
        Role::Tool => push_tool_message(input, &message.content),
    }
}

fn push_user_message(input: &mut Vec<Value>, content: &[ContentPart]) {
    let mut parts = Vec::new();
    for part in content {
        match part {
            ContentPart::Text { text } => {
                parts.push(json!({ "type": "input_text", "text": text }));
            }
            ContentPart::Image { data, media_type } => {
                parts.push(json!({
                    "type": "input_image",
                    "image_url": data_url(media_type, data),
                }));
            }
            ContentPart::Document {
                data,
                media_type,
                filename,
            } => {
                let default_name = if media_type == "application/pdf" {
                    "document.pdf"
                } else {
                    "file"
                };
                parts.push(json!({
                    "type": "input_file",
                    "filename": filename.as_deref().unwrap_or(default_name),
                    "file_data": data_url(media_type, data),
                }));
            }
            ContentPart::ToolCall { .. } | ContentPart::ToolResult { .. } => {}
        }
    }
    if !parts.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "user",
            "content": parts,
        }));
    }
}

fn push_assistant_message(input: &mut Vec<Value>, content: &[ContentPart]) {
    let mut text_parts = Vec::new();
    for part in content {
        match part {
            ContentPart::Text { text } if !text.is_empty() => {
                text_parts.push(json!({ "type": "output_text", "text": text }));
            }
            ContentPart::ToolCall {
                id,
                name,
                input: args_val,
            } => {
                if !text_parts.is_empty() {
                    input.push(json!({
                        "type": "message",
                        "role": "assistant",
                        "status": "completed",
                        "content": std::mem::take(&mut text_parts),
                    }));
                }
                let args = match args_val {
                    Value::String(s) => s.clone(),
                    other => other.to_string(),
                };
                input.push(json!({
                    "type": "function_call",
                    "call_id": id,
                    "name": name,
                    "arguments": args,
                }));
            }
            _ => {}
        }
    }
    if !text_parts.is_empty() {
        input.push(json!({
            "type": "message",
            "role": "assistant",
            "status": "completed",
            "content": text_parts,
        }));
    }
}

fn push_tool_message(input: &mut Vec<Value>, content: &[ContentPart]) {
    for part in content {
        if let ContentPart::ToolResult {
            tool_call_id,
            content,
            ..
        } = part
        {
            input.push(json!({
                "type": "function_call_output",
                "call_id": tool_call_id,
                "output": content,
            }));
        }
    }
}

#[derive(Debug, Default)]
struct ToolAcc {
    call_id: String,
    name: String,
    args: String,
    started: bool,
    emitted: bool,
}

impl ToolAcc {
    fn start_events(&mut self) -> Vec<LlmEvent> {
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

    fn close_events(&mut self) -> Vec<LlmEvent> {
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
    text: String,
    text_started: bool,
    text_emitted_items: BTreeSet<String>,
    output_items: BTreeMap<u64, String>,
    tools: BTreeMap<String, ToolAcc>,
    tool_order: Vec<String>,
    had_tools: bool,
    reasoning_delta_seen: BTreeSet<String>,
    finish_reason: Option<String>,
    usage: Usage,
    pub(crate) done: bool,
}

impl Decoder {
    pub(crate) fn had_completion(&self) -> bool {
        self.done || self.finish_reason.is_some()
    }

    fn item_key(&self, value: &Value) -> String {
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

    fn register_tool(&mut self, key: String, item: &Value, events: &mut Vec<LlmEvent>) {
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

    fn close_all_tools(&mut self, events: &mut Vec<LlmEvent>) {
        let order = std::mem::take(&mut self.tool_order);
        for key in order {
            if let Some(mut acc) = self.tools.remove(&key) {
                events.extend(acc.close_events());
            }
        }
    }

    fn handle_terminal_response(
        &mut self,
        value: &Value,
        event_type: &str,
        events: &mut Vec<LlmEvent>,
    ) {
        if let Some(response) = value.get("response") {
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

fn map_usage(usage: &Value) -> Usage {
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
        cost: usage.get("cost").and_then(Value::as_f64),
        requests: Some(1),
    }
}
