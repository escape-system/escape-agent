//! Model capability & thinking/reasoning inference for dynamically discovered models.

use crate::catalog::variants::ReasoningSupport;
use crate::registry::ProviderRegistry;
use crate::{ModelInfo, Protocol};

const NON_REASONING_KEYWORDS: &[&str] = &[
    "embed",
    "embedding",
    "whisper",
    "tts",
    "dall-e",
    "imagen",
    "veo",
    "moderation",
    "transcri",
    "realtime",
    "computer-use-preview",
];

fn strip_vendor_prefix(lower_id: &str) -> &str {
    match lower_id.split_once('/') {
        Some((_, rest)) if !rest.is_empty() => rest,
        _ => lower_id,
    }
}

fn is_non_reasoning_media(lower_id: &str) -> bool {
    NON_REASONING_KEYWORDS
        .iter()
        .any(|kw| lower_id.contains(kw))
}

fn effort_support(values: &[&str], toggle: bool) -> ReasoningSupport {
    ReasoningSupport {
        supported: true,
        toggle,
        effort: Some(values.iter().map(|v| (*v).to_owned()).collect()),
        budget: None,
    }
}

fn toggle_support() -> ReasoningSupport {
    ReasoningSupport {
        supported: true,
        toggle: true,
        effort: None,
        budget: None,
    }
}

fn budget_support(min: Option<i64>, max: Option<i64>) -> ReasoningSupport {
    ReasoningSupport {
        supported: true,
        toggle: false,
        effort: None,
        budget: Some((min, max)),
    }
}

fn infer_claude_support(base: &str) -> Option<ReasoningSupport> {
    if !base.starts_with("claude-") {
        return None;
    }
    // Modern Claude 4.5 / 4.6 / 5+ models support adaptive + effort levels;
    // Claude 3.7 and 4.0/4.1 Sonnet/Opus models expose manual thinking budget toggles.
    if base.contains("4-6")
        || base.contains("4.6")
        || base.contains("4-7")
        || base.contains("4.7")
        || base.contains("-5-")
        || base.contains("-5.")
        || base.ends_with("-5")
    {
        return Some(effort_support(&["low", "medium", "high", "max"], false));
    }
    if base.contains("opus-4-5") || base.contains("opus-4.5") {
        return Some(effort_support(&["low", "medium", "high"], false));
    }
    if base.contains("sonnet-4-5")
        || base.contains("sonnet-4.5")
        || base.contains("haiku-4-5")
        || base.contains("haiku-4.5")
        || base.contains("sonnet-4-")
        || base.contains("opus-4-")
        || base.ends_with("sonnet-4")
        || base.ends_with("opus-4")
        || base.contains("claude-3-7")
        || base.contains("claude-3.7")
    {
        return Some(budget_support(Some(1024), Some(32_000)));
    }
    None
}

fn infer_gemini_support(base: &str) -> Option<ReasoningSupport> {
    if !(base.starts_with("gemini-") || base.starts_with("antigravity-")) {
        return None;
    }
    if base.starts_with("gemini-1.") || base.starts_with("gemini-2.0") {
        return None;
    }
    if base.starts_with("gemini-2.5") {
        // Gemini 2.5 models use token `thinkingBudget` via `thinkingConfig`.
        let max_budget = if base.contains("pro") { 32_768 } else { 24_576 };
        let min_budget = if base.contains("pro") { 128 } else { 0 };
        return Some(budget_support(Some(min_budget), Some(max_budget)));
    }
    if base.starts_with("gemini-4-helium")
        || base.starts_with("gemini-4-hydrogen")
        || base.starts_with("gemini-4-neon")
    {
        return Some(effort_support(&["low", "medium", "high", "xhigh"], false));
    }
    if base.starts_with("gemini-3")
        || base.starts_with("gemini-4")
        || base.starts_with("antigravity-")
    {
        return Some(effort_support(&["low", "medium", "high"], false));
    }
    None
}

fn infer_openai_support(base: &str) -> Option<ReasoningSupport> {
    if base.starts_with("gpt-5") && !base.contains("chat-latest") {
        return Some(effort_support(&["low", "medium", "high", "xhigh"], false));
    }
    let is_o_series = base == "o1"
        || base == "o3"
        || base.starts_with("o1-")
        || base.starts_with("o3-")
        || base.starts_with("o4-")
        || base.starts_with("codex-mini");
    if is_o_series && !base.starts_with("o1-mini") && !base.starts_with("o1-preview") {
        return Some(effort_support(&["low", "medium", "high"], false));
    }
    None
}

fn contains_bounded_token(haystack: &str, token: &str) -> bool {
    let mut start = 0;
    while let Some(rel) = haystack[start..].find(token) {
        let idx = start + rel;
        let end = idx + token.len();
        let before_ok = haystack[..idx]
            .chars()
            .next_back()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric());
        let after_ok = haystack[end..]
            .chars()
            .next()
            .is_none_or(|ch| !ch.is_ascii_alphanumeric());
        if before_ok && after_ok {
            return true;
        }
        start = idx + token.len();
    }
    false
}

/// Match Kimi K3 / K3.2 model ids on token boundaries so unrelated ids such as
/// `rk3288`, `k3.20`, or `kimi-k32` never false-match.
pub(crate) fn is_kimi_k3_family(lower_id: &str) -> bool {
    contains_bounded_token(lower_id, "kimi-k3")
        || contains_bounded_token(lower_id, "k3.2")
        || contains_bounded_token(lower_id, "k3-2")
}

fn infer_open_weights_support(base: &str) -> Option<ReasoningSupport> {
    if base.contains("deepseek-r1")
        || base.contains("deepseek-reasoner")
        || base.contains("deepseek-v3.2")
        || base.contains("deepseek-v4")
    {
        return Some(effort_support(&["low", "high", "max"], true));
    }
    if base.starts_with("qwq")
        || base.starts_with("qwen3")
        || base.starts_with("qwen4")
        || base.starts_with("qwen-3")
        || base.starts_with("qwen-4")
    {
        return Some(effort_support(&["low", "medium", "high"], true));
    }
    if base.starts_with("glm-4.5")
        || base.starts_with("glm-4.6")
        || base.starts_with("glm-4.7")
        || base.starts_with("glm-5")
    {
        return Some(effort_support(&["low", "high", "max"], true));
    }
    if is_kimi_k3_family(base) {
        return Some(effort_support(&["low", "high", "max"], false));
    }
    if base.contains("kimi-k2.5")
        || base.contains("kimi-k2-5")
        || base.contains("kimi-k2.6")
        || base.contains("kimi-k2-6")
        || base.contains("minimax-m2")
    {
        return Some(toggle_support());
    }
    None
}

/// Infer [`ReasoningSupport`] for a discovered model lacking `models.dev` variant metadata.
#[must_use]
pub fn infer_reasoning_support(
    provider_id: &str,
    model_id: &str,
    protocol: Protocol,
) -> Option<ReasoningSupport> {
    if protocol == Protocol::Unsupported {
        return None;
    }
    let lower = model_id.to_ascii_lowercase();
    if is_non_reasoning_media(&lower) {
        return None;
    }
    let base = strip_vendor_prefix(&lower);
    let _ = provider_id;
    infer_claude_support(base)
        .or_else(|| infer_gemini_support(base))
        .or_else(|| infer_openai_support(base))
        .or_else(|| infer_open_weights_support(base))
}

/// Synthesize thinking/reasoning `variants` onto `model` if none were explicitly published.
pub fn infer_discovered_variants(
    registry: &ProviderRegistry,
    model: &mut ModelInfo,
    default_package: Option<&str>,
) {
    if !model.variants.is_empty() || model.protocol == Protocol::Unsupported {
        return;
    }
    let Some(support) =
        infer_reasoning_support(&model.provider_id, &model.model_id, model.protocol)
    else {
        return;
    };
    let package = model
        .package
        .as_deref()
        .or(default_package)
        .or_else(|| {
            registry
                .descriptor(&model.provider_id)
                .and_then(|d| d.default_package.as_deref())
        })
        .unwrap_or(match model.protocol {
            Protocol::AnthropicMessages => "@ai-sdk/anthropic",
            Protocol::Gemini | Protocol::GeminiInteractions => "@ai-sdk/google",
            Protocol::OpenAiResponses => "@ai-sdk/openai",
            _ => "@ai-sdk/openai-compatible",
        });
    let variants = registry.synthesize_variants(model, package, model.protocol, &support);
    if !variants.is_empty() {
        model.variants = std::sync::Arc::new(variants);
    }
}
