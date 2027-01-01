//! Reasoning variant synthesis per protocol.

mod claude_gemini;
mod providers_openai;
mod providers_regional;

use std::sync::Arc;

use serde_json::{Map, Value};

use super::cost::unsigned;
use super::source::SourceReasoning;
use super::types::{ModelInfo, Protocol, Variant};
use super::util::strings;

use claude_gemini::{anthropic_variants, gemini_variants};
use providers_openai::{
    baseten_variants, cloudflare_ai_gateway_variants, cohere_variants, deepinfra_variants,
    deepseek_variants, nvidia_variants, open_responses_variants, openai_responses_variants,
    openai_variants, openrouter_variants, venice_variants, vercel_chat_variants,
    vercel_gateway_variants, vercel_messages_variants, vercel_responses_variants,
    vertex_chat_variants, workers_ai_variants,
};
use providers_regional::{
    alibaba_chat_variants, alibaba_messages_variants, minimax_messages_variants,
    moonshot_chat_variants, moonshot_messages_variants, zai_chat_variants, zai_messages_variants,
};

// ---------------------------------------------------------------------------
// Variants
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct ReasoningSupport {
    pub supported: bool,
    pub toggle: bool,
    pub effort: Option<Vec<String>>,
    pub budget: Option<(Option<i64>, Option<i64>)>,
}

impl ReasoningSupport {
    pub(super) fn from_source(source: &SourceReasoning) -> Self {
        if !source.supported {
            return Self::default();
        }
        Self {
            supported: true,
            toggle: source.toggle,
            effort: source.effort.as_ref().map(|values| {
                values
                    .iter()
                    .filter(|value| value.as_str() != "default")
                    .cloned()
                    .collect()
            }),
            budget: source
                .budget
                .as_ref()
                .map(|budget| (budget.min, budget.max)),
        }
    }
}

pub(crate) fn reasoning_support_from_config(value: &Value) -> ReasoningSupport {
    let Some(object) = value.as_object() else {
        return ReasoningSupport::default();
    };
    if object.get("supported").and_then(Value::as_bool) != Some(true) {
        return ReasoningSupport::default();
    }
    ReasoningSupport {
        supported: true,
        toggle: object
            .get("toggle")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        effort: object
            .get("effort")
            .and_then(Value::as_array)
            .map(|values| strings(values))
            .map(|values| {
                values
                    .into_iter()
                    .filter(|value| value != "default")
                    .collect()
            }),
        budget: object
            .get("budget")
            .and_then(Value::as_object)
            .map(|budget| {
                (
                    budget.get("min").and_then(Value::as_i64),
                    budget.get("max").and_then(Value::as_i64),
                )
            }),
    }
}

#[derive(Clone, Copy)]
pub(super) enum SupportKind<'a> {
    Effort(&'a [String]),
    Toggle,
    Budget((Option<i64>, Option<i64>)),
}

#[allow(
    clippy::too_many_lines,
    reason = "package-based dispatch mirrors upstream variant synthesis in one table"
)]
/// Synthesize thinking/reasoning request variants via the modular [`crate::registry::ProviderRegistry`].
pub(crate) fn variants_for(
    model: &ModelInfo,
    package: &str,
    protocol: Protocol,
    support: &ReasoningSupport,
) -> Vec<Variant> {
    crate::registry::builtin_registry().synthesize_variants(model, package, protocol, support)
}

pub(crate) fn synthesize_builtin_variants(
    model: &ModelInfo,
    package: &str,
    protocol: Protocol,
    support: &ReasoningSupport,
) -> Vec<Variant> {
    let has_controls = support.toggle || support.effort.is_some() || support.budget.is_some();
    if !support.supported && !has_controls {
        return Vec::new();
    }
    if protocol == Protocol::OpenAiChat
        && model.provider_id == "opencode-go"
        && model.id == "hungerg-free"
    {
        return vec![with_settings(
            "max",
            Map::from_iter([(
                "reasoningEffort".to_string(),
                Value::String("max".to_string()),
            )]),
        )];
    }
    let package_lower = package.to_ascii_lowercase();
    let toggle = if support.toggle {
        resolve_for_package(model, &package_lower, protocol, SupportKind::Toggle)
    } else {
        Vec::new()
    };
    let main = if let Some(values) = support.effort.as_deref() {
        resolve_for_package(model, &package_lower, protocol, SupportKind::Effort(values))
    } else if let Some(budget) = support.budget {
        resolve_for_package(model, &package_lower, protocol, SupportKind::Budget(budget))
    } else {
        toggle.clone()
    };

    let mut combined: Vec<Variant> = toggle
        .into_iter()
        .filter(|variant| variant.id == "none")
        .chain(main)
        .collect();
    let mut seen = Vec::with_capacity(combined.len());
    combined.retain(|variant| {
        if seen.contains(&variant.id) {
            false
        } else {
            seen.push(variant.id.clone());
            true
        }
    });
    combined
}

fn resolve_for_package(
    model: &ModelInfo,
    package: &str,
    protocol: Protocol,
    support: SupportKind<'_>,
) -> Vec<Variant> {
    match package {
        "@opencode/ai/providers/openai"
        | "@opencode/ai/providers/openai/responses"
        | "@opencode/ai/providers/azure"
        | "@opencode/ai/providers/azure/responses"
        | "@opencode/ai/providers/amazon-bedrock/mantle"
        | "@opencode/ai/providers/amazon-bedrock/mantle/responses"
        | "@opencode/ai/providers/alibaba/responses"
        | "@opencode/ai/providers/meta"
        | "@opencode/ai/providers/meta/responses"
        | "@opencode/ai/providers/minimax/responses"
        | "@opencode/ai/providers/moonshot/responses"
        | "@opencode/ai/providers/zai-coding-plan/responses" => {
            return openai_responses_variants(support);
        }
        "@opencode/ai/providers/openai-compatible/responses"
        | "@opencode/ai/providers/openai-compatible-responses"
        | "@opencode/ai/providers/google-vertex/responses"
        | "@opencode/ai/providers/xai"
        | "@opencode/ai/providers/digitalocean/responses"
        | "@opencode/ai/providers/openrouter/responses"
        | "@opencode/ai/providers/venice/responses" => {
            return open_responses_variants(support);
        }
        "@opencode/ai/providers/cloudflare-ai-gateway" => {
            return cloudflare_ai_gateway_variants(model, support);
        }
        "@opencode/ai/providers/vercel-ai-gateway" | "aisdk:@ai-sdk/gateway" => {
            return vercel_gateway_variants(model, support);
        }
        "@opencode/ai/providers/vercel-ai-gateway/responses" => {
            return vercel_responses_variants(model, support);
        }
        "@opencode/ai/providers/vercel-ai-gateway/messages" => {
            return vercel_messages_variants(model, support);
        }
        "@opencode/ai/providers/vercel-ai-gateway/chat" => {
            return vercel_chat_variants(model, support);
        }
        "@opencode/ai/providers/cohere" | "@opencode/ai/providers/cohere/chat" => {
            return cohere_variants(model, support);
        }
        "@opencode/ai/providers/deepseek" => return deepseek_variants(support),
        "@opencode/ai/providers/zai"
        | "@opencode/ai/providers/zai/chat"
        | "@opencode/ai/providers/zai-coding-plan"
        | "@opencode/ai/providers/zai-coding-plan/chat" => {
            return zai_chat_variants(model, package, support);
        }
        "@opencode/ai/providers/zai-coding-plan/messages" => {
            return zai_messages_variants(model, support);
        }
        "@opencode/ai/providers/moonshot" | "@opencode/ai/providers/moonshot/chat" => {
            return moonshot_chat_variants(model, support);
        }
        "@opencode/ai/providers/moonshot/messages" => {
            return moonshot_messages_variants(model, support);
        }
        "@opencode/ai/providers/alibaba" | "@opencode/ai/providers/alibaba/chat" => {
            return alibaba_chat_variants(model, support);
        }
        "@opencode/ai/providers/alibaba/messages" => {
            return alibaba_messages_variants(model, support);
        }
        "@opencode/ai/providers/minimax" | "@opencode/ai/providers/minimax/messages"
            if protocol == Protocol::AnthropicMessages =>
        {
            return minimax_messages_variants(model, support);
        }
        "@opencode/ai/providers/openrouter" => return openrouter_variants(model, support),
        "@opencode/ai/providers/venice" | "aisdk:venice-ai-sdk-provider" => {
            return venice_variants(support);
        }
        "@opencode/ai/providers/deepinfra" => return deepinfra_variants(model, support),
        "@opencode/ai/providers/cloudflare-workers-ai" => return workers_ai_variants(support),
        "@opencode/ai/providers/baseten" => return baseten_variants(model, support),
        "@opencode/ai/providers/google-vertex/chat" => return vertex_chat_variants(model, support),
        "@opencode/ai/providers/openai-compatible" if model.provider_id == "nvidia" => {
            return nvidia_variants(model, support);
        }
        _ => {}
    }

    match protocol {
        Protocol::OpenAiChat => openai_variants(model, support),
        Protocol::OpenAiResponses => open_responses_variants(support),
        Protocol::AnthropicMessages => anthropic_variants(model, support),
        Protocol::Gemini | Protocol::GeminiInteractions => gemini_variants(model, support),
        Protocol::Unsupported => Vec::new(),
    }
}

pub(super) fn settings_variant(id: &str, settings: &Value) -> Variant {
    Variant {
        id: crate::catalog::SharedStr::intern(id),
        settings: settings.as_object().map(|map| Arc::new(map.clone())),
        headers: None,
        body: None,
    }
}

pub(super) fn body_variant(id: &str, body: &Value) -> Variant {
    Variant {
        id: crate::catalog::SharedStr::intern(id),
        settings: None,
        headers: None,
        body: body.as_object().map(|map| Box::new(map.clone())),
    }
}

pub(super) fn with_settings(id: &str, inner: Map<String, Value>) -> Variant {
    settings_variant(id, &Value::Object(inner))
}

pub(super) fn with_settings_and_body(id: &str, settings: &Value, body: &Value) -> Variant {
    Variant {
        id: crate::catalog::SharedStr::intern(id),
        settings: settings.as_object().map(|map| Arc::new(map.clone())),
        headers: None,
        body: body.as_object().map(|map| Box::new(map.clone())),
    }
}

pub(super) fn effort_values(values: &[String], defaults: &[&str]) -> Vec<String> {
    if values.is_empty() {
        defaults.iter().map(|value| (*value).to_string()).collect()
    } else {
        values.to_vec()
    }
}

pub(super) fn toggle_variants(off: &Value, on: &Value) -> Vec<Variant> {
    vec![
        settings_variant("none", off),
        settings_variant("thinking", on),
    ]
}

pub(super) fn budget_variants(
    model: &ModelInfo,
    budget: (Option<i64>, Option<i64>),
    ceiling: u64,
    build: impl Fn(u64) -> Value,
) -> Vec<Variant> {
    let output_ceiling = model.limit.output.max(1);
    let maximum = budget
        .1
        .map_or(ceiling.saturating_sub(1), unsigned)
        .min(output_ceiling.saturating_sub(1))
        .min(ceiling.saturating_sub(1));
    if maximum == 0 {
        return Vec::new();
    }
    let high = unsigned(budget.0.unwrap_or(0))
        .max(maximum.div_ceil(2))
        .min(maximum);
    vec![
        settings_variant("high", &build(high)),
        settings_variant("max", &build(maximum)),
    ]
}
