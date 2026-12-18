//! Turn prompt assembly, usage accounting, and terminal outcome helpers.

use escape_antigravity::acp::outcome::{TurnOutcomeClassification, parse_rfc3339_utc_ms};
use escape_runtime::{HarnessTurnOutcome, HarnessTurnRequest};
use escape_types::message::{FinishReason, StructuredError};

pub(super) fn build_prompt_for_attempt(
    request: &HarnessTurnRequest,
    created_fresh: bool,
    retry_after_rotation: bool,
    system_prompt_appended: bool,
) -> String {
    let mut sections: Vec<String> = Vec::new();
    if created_fresh
        && !system_prompt_appended
        && let Some(sys) = request
            .system_append
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        sections.push(format!(
            "<system-instructions>\n{sys}\n</system-instructions>"
        ));
    }
    if (created_fresh || retry_after_rotation)
        && let Some(summary) = request
            .transcript_summary
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
    {
        sections.push(format!(
            "<conversation_history>\n{summary}\n</conversation_history>"
        ));
    }
    sections.push(request.prompt_text.clone());
    sections.join("\n\n")
}

#[derive(Debug, Default, Clone, Copy)]
pub(super) struct UsageAccumulator {
    pub(super) input: i64,
    pub(super) output: i64,
    pub(super) reasoning: i64,
    pub(super) cache_read: i64,
    pub(super) cost: f64,
}

impl UsageAccumulator {
    pub(super) fn any_nonzero(self) -> bool {
        self.input > 0
            || self.output > 0
            || self.reasoning > 0
            || self.cache_read > 0
            || self.cost > 0.0
    }
}

pub(super) fn build_acp_structured_error(fail: &TurnOutcomeClassification) -> StructuredError {
    let mut parts = vec![fail.message.clone()];
    if let Some(code) = &fail.code
        && !code.is_empty()
    {
        parts.push(format!("code: {code}"));
    }
    if let Some(reset_at) = &fail.reset_at
        && !reset_at.is_empty()
    {
        parts.push(format!("resetAt: {reset_at}"));
    }
    if let Some(url) = &fail.verification_url
        && !url.is_empty()
    {
        parts.push(format!("verificationUrl: {url}"));
    }
    let mut err = StructuredError::new("ProviderError", parts.join(" | "));
    if let Some(reset_ms) = fail.reset_at.as_deref().and_then(parse_rfc3339_utc_ms) {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()
            .and_then(|d| i64::try_from(d.as_millis()).ok())
            .unwrap_or(0);
        if reset_ms > now_ms {
            err.retry_after_ms = Some(reset_ms - now_ms);
        }
    }
    err
}

pub(super) fn error_outcome(
    acp_session_id: Option<String>,
    message: String,
    usage: UsageAccumulator,
) -> HarnessTurnOutcome {
    HarnessTurnOutcome {
        acp_session_id,
        interrupted: false,
        finish: FinishReason::Error,
        raw_finish: None,
        error: Some(StructuredError::new("ProviderError", message)),
        input_tokens: usage.input,
        output_tokens: usage.output,
        reasoning_tokens: usage.reasoning,
        cache_read_tokens: usage.cache_read,
        cost: usage.cost,
    }
}

pub(super) fn map_stop_reason(reason: &str) -> FinishReason {
    match reason {
        "end_turn" => FinishReason::Stop,
        "max_tokens" => FinishReason::Length,
        "refusal" => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    }
}
