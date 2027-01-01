use std::sync::Arc;

use serde_json::{Map, Value};

use super::super::convert::protocol_for;
use super::super::variants::{ReasoningSupport, variants_for};
use super::super::{Cost, CostCache, ModelInfo, Protocol};
use super::{MIN_PLAUSIBLE_PROVIDER_MODELS, NOUS_BASE_URL, NOUS_PROVIDER_ID};
use crate::error::LlmError;

/// Parse Nous Research's OpenRouter-compatible `/v1/models` payload into
/// catalog models for [`NOUS_PROVIDER_ID`].
pub fn parse_nous_models(body: &str) -> Result<Vec<ModelInfo>, LlmError> {
    parse_openrouter_shaped(
        body,
        NOUS_PROVIDER_ID,
        NOUS_BASE_URL,
        "@ai-sdk/openai-compatible",
        "nous",
    )
}

/// Parse an OpenRouter-shaped `/models` payload into catalog models for one provider.
pub(in crate::catalog) fn parse_openrouter_shaped(
    body: &str,
    provider_id: &str,
    base_url: &str,
    package: &str,
    label: &str,
) -> Result<Vec<ModelInfo>, LlmError> {
    let value: Value = serde_json::from_str(body).map_err(|error| LlmError::Catalog {
        message: format!("{label} model list is not JSON: {error}"),
    })?;
    let Some(rows) = value.get("data").and_then(Value::as_array) else {
        return Err(LlmError::Catalog {
            message: format!("{label} model list has no `data` array"),
        });
    };
    if rows.len() < MIN_PLAUSIBLE_PROVIDER_MODELS {
        return Err(LlmError::Catalog {
            message: format!(
                "{label} model list has {} models (< {MIN_PLAUSIBLE_PROVIDER_MODELS})",
                rows.len()
            ),
        });
    }
    let context = OpenRouterShape {
        provider_id,
        base_url,
        package,
        protocol: protocol_for(package),
    };
    let models: Vec<ModelInfo> = rows
        .iter()
        .filter_map(|row| parse_openrouter_shaped_row(&context, row))
        .collect();
    if models.is_empty() {
        return Err(LlmError::Catalog {
            message: format!("{label} model list contained no usable ids"),
        });
    }
    Ok(models)
}

struct OpenRouterShape<'a> {
    provider_id: &'a str,
    base_url: &'a str,
    package: &'a str,
    protocol: Protocol,
}

fn parse_openrouter_shaped_row(context: &OpenRouterShape<'_>, row: &Value) -> Option<ModelInfo> {
    let id = row
        .get("id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())?;
    let name = row
        .get("name")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .unwrap_or(id);
    let mut model = base_openrouter_shaped_model(context, id, name);
    model.canonical = row
        .get("canonical_slug")
        .and_then(Value::as_str)
        .map(crate::catalog::SharedStr::intern);
    if let Some(created) = row.get("created").and_then(Value::as_i64) {
        model.time.released = created.saturating_mul(1000);
    }
    apply_openrouter_shaped_capabilities(&mut model, id, row, context);
    if let Some(pricing) = row.get("pricing").and_then(Value::as_object)
        && let Some(cost) = parse_openrouter_cost(pricing)
    {
        model.cost = Arc::new(vec![cost]);
    }
    Some(model)
}

fn base_openrouter_shaped_model(context: &OpenRouterShape<'_>, id: &str, name: &str) -> ModelInfo {
    let mut settings = Map::new();
    settings.insert(
        "baseURL".to_owned(),
        Value::String(context.base_url.to_owned()),
    );
    let mut model = ModelInfo::default_for(context.provider_id, id);
    model.name = crate::catalog::SharedStr::intern(name);
    model.package = Some(crate::catalog::SharedStr::intern(context.package));
    model.protocol = context.protocol;
    model.settings = Some(Arc::new(settings));
    model
}

fn apply_openrouter_shaped_capabilities(
    model: &mut ModelInfo,
    id: &str,
    row: &Value,
    context: &OpenRouterShape<'_>,
) {
    let arch = row.get("architecture");
    if arch
        .and_then(|a| a.get("modality"))
        .and_then(Value::as_str)
        .is_some_and(|modality| modality.contains("->embeddings"))
    {
        model.kind = Some(crate::catalog::SharedStr::intern("embedding"));
    }
    if let Some(inputs) = arch
        .and_then(|a| a.get("input_modalities"))
        .and_then(Value::as_array)
    {
        let parsed = normalize_openrouter_modalities(inputs);
        if !parsed.is_empty() {
            Arc::make_mut(&mut model.capabilities).input = parsed;
        }
    }
    if let Some(outputs) = arch
        .and_then(|a| a.get("output_modalities"))
        .and_then(Value::as_array)
    {
        let parsed = normalize_openrouter_modalities(outputs);
        if !parsed.is_empty() {
            Arc::make_mut(&mut model.capabilities).output = parsed;
        }
    }
    let top = row.get("top_provider");
    if let Some(context_limit) = row
        .get("context_length")
        .and_then(Value::as_u64)
        .or_else(|| {
            top.and_then(|t| t.get("context_length"))
                .and_then(Value::as_u64)
        })
    {
        model.limit.context = context_limit;
    }
    if let Some(output) = top
        .and_then(|t| t.get("max_completion_tokens"))
        .and_then(Value::as_u64)
    {
        model.limit.output = output;
    }
    if let Some(params) = row.get("supported_parameters").and_then(Value::as_array) {
        let param_names: Vec<&str> = params.iter().filter_map(Value::as_str).collect();
        Arc::make_mut(&mut model.capabilities).tools =
            param_names.contains(&"tools") || param_names.contains(&"tool_choice");
        if param_names.contains(&"reasoning") || param_names.contains(&"reasoning_effort") {
            let efforts = if id.contains("gemini") || id.contains("claude") {
                vec!["low", "medium", "high", "xhigh", "max"]
            } else {
                vec!["low", "medium", "high", "max"]
            };
            let support = ReasoningSupport {
                supported: true,
                toggle: false,
                effort: Some(efforts.into_iter().map(str::to_owned).collect()),
                budget: None,
            };
            model.variants = Arc::new(variants_for(
                model,
                context.package,
                context.protocol,
                &support,
            ));
        }
    }
}

fn normalize_openrouter_modalities(entries: &[Value]) -> Vec<crate::catalog::SharedStr> {
    let mut out = Vec::new();
    for entry in entries.iter().filter_map(Value::as_str) {
        let normalized = match entry {
            "file" => "pdf",
            other => other,
        };
        if !normalized.is_empty() && !out.iter().any(|seen| seen == normalized) {
            out.push(crate::catalog::SharedStr::intern(normalized));
        }
    }
    out
}

fn parse_openrouter_cost(pricing: &Map<String, Value>) -> Option<Cost> {
    let input = price_per_million(pricing.get("prompt"));
    let output = price_per_million(pricing.get("completion"));
    let cache_read = price_per_million(pricing.get("input_cache_read"));
    let cache_write = price_per_million(pricing.get("input_cache_write"));
    if input.is_none() && output.is_none() && cache_read.is_none() && cache_write.is_none() {
        return None;
    }
    Some(Cost {
        input: input.unwrap_or(0.0),
        output: output.unwrap_or(0.0),
        cache: CostCache {
            read: cache_read.unwrap_or(0.0),
            write: cache_write.unwrap_or(0.0),
        },
        ..Cost::default()
    })
}

fn price_per_million(raw: Option<&Value>) -> Option<f64> {
    let per_token = match raw? {
        Value::Number(number) => number.as_f64(),
        Value::String(text) => text.trim().parse::<f64>().ok(),
        _ => None,
    }?;
    (per_token.is_finite() && per_token >= 0.0).then_some(per_token * 1_000_000.0)
}
