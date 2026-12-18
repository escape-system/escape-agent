//! Cloud Code Assist SSE stream decoder translating `v1internal:streamGenerateContent`
//! chunks into `escape_llm::LlmEvent` with cumulative thinking deduplication and signature capture.

mod dedup;
mod parse;

#[cfg(test)]
mod tests;

use crate::accounts::ModelFamily;
use crate::rotation::RateLimitReason;
use crate::signature_cache::SignatureCache;
use dedup::compute_dedup_delta;
use escape_llm::{LlmEvent, ToolDef, Usage};
use parse::{
    append_utf8_chunk, extract_sse_data, map_finish_reason, pop_next_sse_frame, update_usage,
};
use serde_json::Value;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};

const MAX_SSE_FRAME_BUFFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_STREAM_ACCUMULATED_BYTES: usize = 32 * 1024 * 1024;

/// Stateful decoder for Cloud Code Assist SSE byte chunks.
#[derive(Debug)]
pub struct CloudCodeSseDecoder {
    raw_bytes: Vec<u8>,
    buffer: String,
    text_started: bool,
    full_text: String,
    full_reasoning: String,
    current_thought: String,
    current_thought_signed: bool,
    tool_calls_emitted: usize,
    finish_reason: Option<String>,
    prompt_block_reason: Option<String>,
    usage: Usage,
    emitted_any_output: bool,
    family: ModelFamily,
    session_key: String,
    signature_cache: Option<Arc<Mutex<SignatureCache>>>,
    tool_schemas: HashMap<String, Value>,
    now_ms: i64,
}

impl CloudCodeSseDecoder {
    /// Create a new SSE decoder bound to a target model family and optional [`SignatureCache`].
    #[must_use]
    pub fn new(
        family: ModelFamily,
        session_key: String,
        signature_cache: Option<Arc<Mutex<SignatureCache>>>,
        now_ms: i64,
    ) -> Self {
        Self {
            raw_bytes: Vec::new(),
            buffer: String::new(),
            text_started: false,
            full_text: String::new(),
            full_reasoning: String::new(),
            current_thought: String::new(),
            current_thought_signed: false,
            tool_calls_emitted: 0,
            finish_reason: None,
            prompt_block_reason: None,
            usage: Usage::default(),
            emitted_any_output: false,
            family,
            session_key,
            signature_cache,
            tool_schemas: HashMap::new(),
            now_ms,
        }
    }

    /// Attach original caller tool schemas so stringified non-string enums are coerced back.
    #[must_use]
    pub fn with_tool_schemas(mut self, tools: &[ToolDef]) -> Self {
        self.tool_schemas = tools
            .iter()
            .map(|t| (t.name.clone(), t.input_schema.clone()))
            .collect();
        self
    }

    /// True if any meaningful text, reasoning, or tool call has been emitted so far.
    #[must_use]
    pub const fn has_emitted_output(&self) -> bool {
        self.emitted_any_output
    }

    /// Push raw UTF-8 chunk bytes into the decoder and collect newly decoded [`LlmEvent`]s.
    pub fn push_bytes(&mut self, chunk: &[u8]) -> Result<Vec<LlmEvent>, StreamDecodeFailure> {
        if self.raw_bytes.len().saturating_add(chunk.len()) > MAX_SSE_FRAME_BUFFER_BYTES {
            return Err(StreamDecodeFailure::Fatal(
                "Cloud Code SSE raw buffer exceeded 16 MiB limit".to_owned(),
            ));
        }
        append_utf8_chunk(&mut self.raw_bytes, chunk, &mut self.buffer);
        if self.buffer.len() > MAX_SSE_FRAME_BUFFER_BYTES {
            return Err(StreamDecodeFailure::Fatal(
                "Cloud Code SSE frame buffer exceeded 16 MiB limit".to_owned(),
            ));
        }
        let mut events = Vec::new();

        while let Some(frame) = pop_next_sse_frame(&mut self.buffer) {
            if let Some(data) = extract_sse_data(&frame) {
                if data == "[DONE]" {
                    continue;
                }
                self.handle_json_frame(&data, &mut events)?;
            }
        }
        if self
            .full_text
            .len()
            .saturating_add(self.full_reasoning.len())
            > MAX_STREAM_ACCUMULATED_BYTES
        {
            return Err(StreamDecodeFailure::Fatal(
                "Cloud Code SSE accumulated text exceeded 32 MiB limit".to_owned(),
            ));
        }
        Ok(events)
    }

    /// Flush any remaining buffered frame at EOF and emit closing span + `Finish` events.
    pub fn finish(&mut self) -> Result<Vec<LlmEvent>, StreamDecodeFailure> {
        if !self.raw_bytes.is_empty() {
            let tail = std::mem::take(&mut self.raw_bytes);
            self.buffer.push_str(&String::from_utf8_lossy(&tail));
        }
        let mut events = Vec::new();
        let rem = std::mem::take(&mut self.buffer);
        if !rem.trim().is_empty()
            && let Some(data) = extract_sse_data(&rem)
            && data != "[DONE]"
        {
            self.handle_json_frame(&data, &mut events)?;
        }

        self.close_text_if_open(&mut events);

        if !self.emitted_any_output {
            if let Some(reason) = self.prompt_block_reason.take() {
                return Err(StreamDecodeFailure::Fatal(format!(
                    "Cloud Code blocked prompt ({reason})"
                )));
            }
            if let Some(reason) = self.finish_reason.as_deref()
                && matches!(
                    reason,
                    "SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII"
                )
            {
                return Err(StreamDecodeFailure::Fatal(format!(
                    "Cloud Code finished without output ({reason})"
                )));
            }
            tracing::warn!(
                reason = "no text, reasoning, or tool-call output in stream",
                finish_reason = ?self.finish_reason,
                prompt_tokens = ?self.usage.input_tokens,
                thoughts_tokens = ?self.usage.reasoning_tokens,
                text_len = self.full_text.len(),
                reasoning_len = self.full_reasoning.len(),
                tool_calls = self.tool_calls_emitted,
                "post-event EmptyStream"
            );
            return Err(StreamDecodeFailure::EmptyStream);
        }

        let mapped_reason =
            map_finish_reason(self.finish_reason.as_deref(), self.tool_calls_emitted > 0);
        events.push(LlmEvent::Finish {
            reason: mapped_reason,
            usage: self.usage.clone(),
        });
        Ok(events)
    }

    fn handle_json_frame(
        &mut self,
        raw_json: &str,
        events: &mut Vec<LlmEvent>,
    ) -> Result<(), StreamDecodeFailure> {
        let val: Value = serde_json::from_str(raw_json).map_err(|err| {
            StreamDecodeFailure::Fatal(format!("invalid Cloud Code SSE JSON: {err}"))
        })?;

        let inner = val.get("response").unwrap_or(&val);

        if let Some(err_obj) = val.get("error").or_else(|| inner.get("error")) {
            let msg = err_obj
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("upstream stream error")
                .to_owned();
            if is_thinking_order_error(&msg) {
                return Err(StreamDecodeFailure::ThinkingBlockOrder(msg));
            }
            return Err(classify_in_band_error(msg));
        }

        if let Some(feedback) = inner.get("promptFeedback")
            && let Some(reason) = feedback.get("blockReason").and_then(Value::as_str)
        {
            let detail = feedback
                .get("blockReasonMessage")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map_or_else(String::new, |msg| format!(": {msg}"));
            self.prompt_block_reason = Some(format!("{reason}{detail}"));
        }

        if let Some(usage) = inner.get("usageMetadata") {
            update_usage(&mut self.usage, usage);
        }

        let Some(candidate) = inner
            .get("candidates")
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
        else {
            return Ok(());
        };

        if let Some(reason) = candidate.get("finishReason").and_then(Value::as_str) {
            self.finish_reason = Some(reason.to_owned());
        }

        if let Some(parts) = candidate
            .get("content")
            .and_then(|c| c.get("parts"))
            .and_then(Value::as_array)
        {
            for part in parts {
                self.process_part(part, events);
            }
        }

        Ok(())
    }

    fn process_part(&mut self, part: &Value, events: &mut Vec<LlmEvent>) {
        let sig = part
            .get("thoughtSignature")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty());

        let is_thought = part
            .get("thought")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if is_thought {
            let text = part.get("text").and_then(Value::as_str).unwrap_or_default();
            if self.current_thought_signed
                && !text.is_empty()
                && !text.starts_with(&self.current_thought)
                && !self.current_thought.ends_with(text)
            {
                self.current_thought.clear();
                self.current_thought_signed = false;
            }
            let delta = if self.current_thought.is_empty()
                && !text.is_empty()
                && !self.full_reasoning.is_empty()
                && text != self.full_reasoning
            {
                compute_dedup_delta(&self.current_thought, text)
            } else {
                compute_dedup_delta(&self.full_reasoning, text)
            };
            if !delta.is_empty() {
                self.close_text_if_open(events);
                self.full_reasoning.push_str(delta);
                self.current_thought.push_str(delta);
                self.emitted_any_output = true;
                events.push(LlmEvent::ReasoningDelta {
                    delta: delta.to_owned(),
                });
            }
            if let Some(signature) = sig {
                self.current_thought_signed = true;
                if !self.current_thought.trim().is_empty()
                    && let Some(ref cache) = self.signature_cache
                    && let Ok(mut guard) = cache.lock()
                {
                    guard.store(
                        &self.session_key,
                        &self.current_thought,
                        signature,
                        self.family,
                        self.now_ms,
                    );
                }
            }
            return;
        }

        if let Some(text) = part.get("text").and_then(Value::as_str)
            && !text.is_empty()
        {
            self.current_thought.clear();
            self.current_thought_signed = false;
            let delta = compute_dedup_delta(&self.full_text, text);
            if !delta.is_empty() {
                if !self.text_started {
                    self.text_started = true;
                    events.push(LlmEvent::TextStart);
                }
                self.full_text.push_str(delta);
                self.emitted_any_output = true;
                events.push(LlmEvent::TextDelta {
                    delta: delta.to_owned(),
                });
            }
        }

        if let Some(fc) = part.get("functionCall")
            && let Some(name) = fc.get("name").and_then(Value::as_str)
        {
            self.current_thought.clear();
            self.current_thought_signed = false;
            self.process_function_call_part(fc, name, sig, events);
        }
    }

    fn process_function_call_part(
        &mut self,
        fc: &Value,
        name: &str,
        sig: Option<&str>,
        events: &mut Vec<LlmEvent>,
    ) {
        self.close_text_if_open(events);
        self.tool_calls_emitted += 1;
        // Preserve the provider's real tool-call id verbatim. Empty/missing ids must
        // NOT be collapsed by name: keep each call distinct with a per-call marker.
        let id = fc
            .get("id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map_or_else(
                || format!("unnamed-call-{}", self.tool_calls_emitted),
                str::to_owned,
            );
        let mut input = fc
            .get("args")
            .cloned()
            .unwrap_or_else(|| Value::Object(serde_json::Map::new()));
        if let Some(orig_schema) = self.tool_schemas.get(name) {
            crate::schema::coerce_tool_args_for_schema(&mut input, orig_schema);
        }
        if let Some(signature) = sig
            && let Some(ref cache) = self.signature_cache
            && let Ok(mut guard) = cache.lock()
        {
            guard.store(
                &self.session_key,
                &format!("__toolcall__:{id}"),
                signature,
                self.family,
                self.now_ms,
            );
            if let Ok(args_json) = serde_json::to_string(&input) {
                guard.store(
                    &self.session_key,
                    &format!("__toolcall_args__:{name}:{args_json}"),
                    signature,
                    self.family,
                    self.now_ms,
                );
            }
        }
        let input_text = serde_json::to_string(&input).unwrap_or_else(|_| "{}".to_owned());
        self.emitted_any_output = true;
        events.push(LlmEvent::ToolInputStart {
            id: id.clone(),
            name: name.to_owned(),
        });
        events.push(LlmEvent::ToolInputEnd {
            id: id.clone(),
            text: input_text,
        });
        events.push(LlmEvent::ToolCall {
            id,
            name: name.to_owned(),
            input,
        });
    }

    fn close_text_if_open(&mut self, events: &mut Vec<LlmEvent>) {
        if self.text_started {
            self.text_started = false;
            events.push(LlmEvent::TextEnd {
                text: self.full_text.clone(),
            });
        }
    }
}

/// Failure modes detected while decoding Cloud Code Assist SSE streams.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamDecodeFailure {
    /// Upstream finished without yielding any text, thinking, or tool call.
    EmptyStream,
    /// Upstream rejected history with thinking-block / signature ordering error.
    ThinkingBlockOrder(String),
    /// In-band SSE error frame reporting a depleted quota window (HTTP status was 200).
    QuotaExhausted(String),
    /// In-band SSE error frame reporting a burst rate limit (HTTP status was 200).
    RateLimited(String),
    /// Non-recoverable upstream stream error.
    Fatal(String),
}

/// Classify an in-band `{"error":{"message":…}}` SSE frame with the shared reason parser so
/// quota/rate-limit frames stay attributable to the serving account instead of failing the turn.
#[must_use]
pub fn classify_in_band_error(message: String) -> StreamDecodeFailure {
    match crate::rotation::parse_rate_limit_reason(200, &message) {
        // `ModelCapacityExhausted` is an account-wide upstream quota stop, so it shares the
        // quota cooldown; `ServerError`/`Unknown` stay fatal (no useful account attribution).
        RateLimitReason::QuotaExhausted | RateLimitReason::ModelCapacityExhausted => {
            StreamDecodeFailure::QuotaExhausted(message)
        }
        RateLimitReason::RateLimitExceeded => StreamDecodeFailure::RateLimited(message),
        RateLimitReason::ServerError | RateLimitReason::Unknown => {
            StreamDecodeFailure::Fatal(message)
        }
    }
}

/// Check if an upstream error message indicates a thinking-block / thought-signature
/// ordering rejection. A bare mention is insufficient; require explicit order-error phrasing.
#[must_use]
pub fn is_thinking_order_error(msg: &str) -> bool {
    let lower = msg.to_ascii_lowercase();
    if lower.contains("thinking_block_order")
        || lower.contains("thinking block order")
        || lower.contains("expected `thinking` or `redacted_thinking`")
    {
        return true;
    }
    let has_signature_term = lower.contains("thought_signature")
        || lower.contains("thought signature")
        || lower.contains("signature in thinking block");
    let has_invalid_signature = lower.contains("invalid signature")
        || lower.contains("invalid thought_signature")
        || lower.contains("invalid thought signature");
    has_signature_term
        && (lower.contains("order")
            || lower.contains("out of sequence")
            || lower.contains("wrong position")
            || lower.contains("missing")
            || lower.contains("corrupt")
            || has_invalid_signature)
}
