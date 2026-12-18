use std::collections::BTreeMap;
use std::sync::Arc;

use escape_config::PermissionRule;
use escape_llm::{ResolvedModel, ToolDef, Usage};
use escape_tools::ToolRegistry;
use escape_types::message::{FinishReason, StructuredError, ToolContent};
use escape_types::payload::EventPayload;
use escape_types::{InterruptReason, ModelRef, SessionInfo, Tokens};
use serde::Serialize;
use serde_json::{Map, Value};

use crate::expectation::Expectation;

use super::assistant::AssistantState;
use super::tools::EagerToolBatch;

/// Per-agent request overrides resolved from `agent.request`.
#[derive(Clone, Debug, Default)]
pub(super) struct AgentRequestOverrides {
    pub(super) temperature: Option<f64>,
    pub(super) top_p: Option<f64>,
    pub(super) headers: BTreeMap<String, String>,
    pub(super) body: Map<String, Value>,
}

/// Configured output truncation limits from root `tool_output`.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ToolOutputLimits {
    pub(super) max_lines: Option<usize>,
    pub(super) max_bytes: Option<usize>,
}

pub(super) fn parse_tool_output_limits(merged: &Value) -> ToolOutputLimits {
    let Some(obj) = merged.get("tool_output").and_then(Value::as_object) else {
        return ToolOutputLimits::default();
    };
    let read_limit = |snake: &str, camel: &str| {
        obj.get(snake)
            .or_else(|| obj.get(camel))
            .and_then(Value::as_u64)
            .and_then(|v| usize::try_from(v).ok())
            .filter(|v| *v > 0)
    };
    ToolOutputLimits {
        max_lines: read_limit("max_lines", "maxLines"),
        max_bytes: read_limit("max_bytes", "maxBytes"),
    }
}

pub(super) fn parse_agent_request_overrides(agent: &Value) -> AgentRequestOverrides {
    let Some(request) = agent.get("request").and_then(Value::as_object) else {
        return AgentRequestOverrides::default();
    };
    let mut headers = BTreeMap::new();
    if let Some(map) = request.get("headers").and_then(Value::as_object) {
        for (key, value) in map {
            if let Some(text) = value.as_str() {
                headers.insert(key.clone(), text.to_owned());
            }
        }
    }
    let mut temperature = None;
    let mut top_p = None;
    let mut body = Map::new();
    if let Some(map) = request.get("body").and_then(Value::as_object) {
        for (key, value) in map {
            match key.as_str() {
                "temperature" => temperature = value.as_f64(),
                "top_p" | "topP" => top_p = value.as_f64(),
                _ => {
                    body.insert(key.clone(), value.clone());
                }
            }
        }
    }
    AgentRequestOverrides {
        temperature,
        top_p,
        headers,
        body,
    }
}

fn merge_json_value(base: &mut Value, overlay: &Value) {
    match (base, overlay) {
        (Value::Object(base_map), Value::Object(overlay_map)) => {
            merge_json_map(base_map, overlay_map);
        }
        (base_slot, overlay_val) => *base_slot = overlay_val.clone(),
    }
}

fn merge_json_map(base: &mut Map<String, Value>, overlay: &Map<String, Value>) {
    for (key, value) in overlay {
        match base.get_mut(key) {
            Some(existing) => merge_json_value(existing, value),
            None => {
                base.insert(key.clone(), value.clone());
            }
        }
    }
}

pub(super) fn apply_model_body_overlay(model: &mut ResolvedModel, overlay: &Map<String, Value>) {
    if overlay.is_empty() {
        return;
    }
    let body = model.model.body.get_or_insert_with(|| Box::new(Map::new()));
    merge_json_map(body, overlay);
}

/// Resolved session state for one execution.
#[derive(Clone, Debug)]
pub(super) struct ResolvedTurn {
    pub(super) info: SessionInfo,
    pub(super) directory: String,
    pub(super) agent_id: String,
    pub(super) model: ResolvedModel,
    pub(super) model_ref: ModelRef,
    pub(super) agent_system: Option<String>,
    pub(super) agent_request: AgentRequestOverrides,
    pub(super) tool_output: ToolOutputLimits,
    pub(super) tool_names: Vec<String>,
    pub(super) registry: Arc<ToolRegistry>,
    pub(super) system: Vec<String>,
    pub(super) tools: Vec<ToolDef>,
    pub(super) epoch_supplement: Option<String>,
    pub(super) base_max_steps: usize,
    pub(super) max_steps: usize,
    pub(super) session_rules: Vec<PermissionRule>,
    pub(super) context_window: u64,
    pub(super) flags: escape_config::SessionFlags,
    pub(super) heavy_mode: bool,
    pub(super) tools_built: bool,
}

/// `session.instructions.updated` (durable, v2).
///
/// `escape-types` owns the wire payload catalog; the runtime defines this locally
/// until the payload lands there so the instruction prefix can still publish
/// deltas. [`crate::Runtime::emit`] persists the payload before publishing it.
#[derive(Debug, Serialize)]
pub(super) struct SessionInstructionsUpdated {
    #[serde(rename = "sessionID")]
    pub(super) session_id: String,
    pub(super) delta: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) text: Option<String>,
}

impl EventPayload for SessionInstructionsUpdated {
    const TYPE: &'static str = "session.instructions.updated";
    const DURABLE: bool = true;
    const VERSION: u32 = 2;
}

#[derive(Debug)]
pub(super) enum ExecutionOutcome {
    Succeeded,
    /// The turn answered on its final, tool-less request because the step
    /// budget ran out. The wire terminal stays `succeeded`; `steps` is the
    /// budget the turn consumed.
    StepLimited {
        steps: u64,
    },
    Failed(StructuredError),
    Interrupted(InterruptReason),
}

#[derive(Debug)]
pub(super) struct StepRun {
    pub(super) state: AssistantState,
    pub(super) calls: Vec<PendingToolCall>,
    pub(super) eager: Option<EagerToolBatch>,
    pub(super) tokens: Tokens,
    pub(super) cost: f64,
}

/// A streaming attempt that ended in a *classifiable* provider failure.
///
/// Only `LlmError::Failure` produces this: an untyped `LlmError::Provider` has
/// no `FailureKind`, so the error is surfaced without a class. No class advances
/// `models.chain` now; the kind exists for typed reporting and key rotation.
#[derive(Debug)]
pub(super) struct StreamFailure {
    pub(super) error: escape_llm::LlmError,
    pub(super) state: AssistantState,
    pub(super) kind: escape_llm::FailureKind,
    /// Provider retry delay hint (`Retry-After` / `google.rpc.RetryInfo`), if any.
    pub(super) retry_after_ms: Option<u64>,
    /// True when nothing was streamed or persisted beyond the initial row, so
    /// the assistant row can be rewritten in place for the next model.
    pub(super) reusable: bool,
}

/// One `stream_step` attempt.
#[derive(Debug)]
pub(super) enum StepAttempt {
    Done(StepRun),
    Retry(StreamFailure),
}

#[derive(Debug, Clone)]
pub(crate) struct PendingToolCall {
    pub(super) index: usize,
    pub(crate) id: String,
    pub(crate) name: String,
    pub(super) input: Map<String, Value>,
    pub(crate) expectation: Option<Expectation>,
    pub(super) invalid: Option<StructuredError>,
}

pub(super) enum AuthFailure {
    Cancelled,
    Denied(StructuredError),
}

/// Authorization result carrying the structured policy denial alongside the
/// compatibility error when a permission check denied the call.
pub(super) struct AuthorizationFailure {
    pub(super) failure: AuthFailure,
    pub(super) policy: Option<Box<escape_types::PolicyDenial>>,
}

#[derive(Debug)]
pub(crate) enum ToolOutcome {
    Completed {
        index: usize,
        input: Map<String, Value>,
        content: Vec<ToolContent>,
        metadata: Option<Map<String, Value>>,
        executed: bool,
    },
    Failed {
        index: usize,
        input: Map<String, Value>,
        error: StructuredError,
        content: Option<Vec<ToolContent>>,
        metadata: Option<Map<String, Value>>,
        executed: bool,
    },
    Cancelled,
}

pub(super) fn finish_reason(raw: &str) -> FinishReason {
    match raw {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "tool_calls" | "tool-calls" | "tool_use" => FinishReason::ToolCalls,
        "content_filter" | "content-filter" => FinishReason::ContentFilter,
        "error" => FinishReason::Error,
        _ => FinishReason::Unknown,
    }
}

pub(super) fn tokens_from_usage(usage: &Usage) -> Tokens {
    let cache_read = saturating_i64(usage.cache_read_input_tokens);
    let cache_write = saturating_i64(usage.cache_write_input_tokens);
    let non_cached = usage.non_cached_input_tokens.map_or_else(
        || {
            saturating_i64(usage.input_tokens)
                .saturating_sub(cache_read)
                .saturating_sub(cache_write)
        },
        |value| saturating_i64(Some(value)),
    );
    Tokens {
        // `TokenUsage.Info.input` is the non-cached part only; cache is carried
        // separately so `input + cache.read + cache.write` is the prompt size.
        // `Tokens::prompt_tokens` is the inclusive helper.
        input: non_cached,
        output: saturating_i64(usage.output_tokens),
        reasoning: saturating_i64(usage.reasoning_tokens),
        cache: escape_types::CacheTokens {
            read: cache_read,
            write: cache_write,
        },
    }
}

pub(super) fn saturating_i64(value: Option<u64>) -> i64 {
    value.map_or(0, |value| i64::try_from(value).unwrap_or(i64::MAX))
}

/// Inclusive prompt size from a stored `tokens` object: non-cached `input` plus
/// cache reads/writes. `None` means the row carries no measured prompt at all,
/// so it cannot anchor an estimate (a fully cached step still can: `input == 0`).
pub(super) fn prompt_tokens_from_store(tokens: &Value) -> Option<u64> {
    let input = tokens.get("input").and_then(Value::as_u64)?;
    let cache_read = tokens
        .get("cache")
        .and_then(|cache| cache.get("read"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_write = tokens
        .get("cache")
        .and_then(|cache| cache.get("write"))
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let prompt = input.saturating_add(cache_read).saturating_add(cache_write);
    (prompt > 0).then_some(prompt)
}

/// Anchor measurement: prompt tokens plus the step output (minus reasoning,
/// which is already inside output). Mirrors the pre-existing arithmetic.
pub(super) fn anchor_measured(prompt_tokens: u64, output: u64, reasoning: u64) -> u64 {
    prompt_tokens.saturating_add(output.saturating_sub(reasoning))
}

#[cfg(test)]
mod tests {
    use super::*;
    use escape_llm::Usage;
    use serde_json::json;

    #[test]
    fn mapper_keeps_input_non_cached_and_prompt_inclusive() {
        let usage = Usage {
            input_tokens: Some(467_593),
            non_cached_input_tokens: Some(393),
            cache_read_input_tokens: Some(467_200),
            cache_write_input_tokens: Some(0),
            ..Usage::default()
        };
        let tokens = tokens_from_usage(&usage);
        assert_eq!(tokens.input, 393);
        assert_eq!(tokens.prompt_tokens(), 467_593);
        assert_eq!(tokens.cache.read, 467_200);
        assert_eq!(tokens.cache.write, 0);
    }

    #[test]
    fn estimate_anchor_uses_prompt_tokens_not_collapsing_to_heuristic() {
        // Cache-heavy anchor: `input` is tiny but the real prompt is large.
        let cache_heavy = json!({
            "input": 393,
            "output": 10,
            "reasoning": 0,
            "cache": {"read": 467_200, "write": 0},
        });
        let prompt = prompt_tokens_from_store(&cache_heavy).expect("cache-heavy anchor");
        assert_eq!(prompt, 467_593);
        assert_eq!(anchor_measured(prompt, 10, 0), 467_603);

        // Fully cached anchor: non-cached input is zero, but it still measures.
        let fully_cached = json!({
            "input": 0,
            "output": 5,
            "reasoning": 0,
            "cache": {"read": 100_000, "write": 0},
        });
        let prompt = prompt_tokens_from_store(&fully_cached).expect("fully cached anchor");
        assert_eq!(prompt, 100_000);
        assert_eq!(anchor_measured(prompt, 5, 0), 100_005);

        // Only a genuinely empty row is rejected, so the heuristic is used.
        let empty = json!({"input": 0, "cache": {"read": 0, "write": 0}});
        assert_eq!(prompt_tokens_from_store(&empty), None);
    }
}
