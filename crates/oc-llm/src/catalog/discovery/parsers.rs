use std::collections::BTreeSet;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::super::convert::protocol_for;
use super::super::refresh::{self, MIN_PLAUSIBLE_PROVIDER_MODELS};
use super::super::time::parse_release_date;
use super::super::types::{Limit, ModelInfo, Protocol};
use super::fetch::inference_base_url;
use super::{
    DEFAULT_ANTHROPIC_PACKAGE, DEFAULT_GEMINI_PACKAGE, DEFAULT_OPENROUTER_PACKAGE, DiscoveryTarget,
};
use crate::error::LlmError;

// ---------------------------------------------------------------------------
// OpenAI-compatible discovery
// ---------------------------------------------------------------------------

pub(super) fn parse_openai_compatible(
    body: &str,
    target: &DiscoveryTarget,
) -> Result<Vec<ModelInfo>, LlmError> {
    let value: Value = serde_json::from_str(body).map_err(|error| LlmError::Catalog {
        message: format!("provider model list is not JSON: {error}"),
    })?;
    let rows = value
        .get("data")
        .and_then(Value::as_array)
        .ok_or_else(provider_list_missing_data)?;
    if rows.len() < MIN_PLAUSIBLE_PROVIDER_MODELS {
        return Err(LlmError::Catalog {
            message: format!(
                "provider model list has {} models (< {MIN_PLAUSIBLE_PROVIDER_MODELS})",
                rows.len()
            ),
        });
    }

    let routed_ids: BTreeSet<String> = rows
        .iter()
        .filter_map(Value::as_object)
        .filter(|row| is_chat_kind(row) && row_has_route(row))
        .filter_map(|row| row.get("id").and_then(Value::as_str))
        .filter(|id| !id.is_empty())
        .map(str::to_owned)
        .collect();
    let mut models = if routed_ids.is_empty() {
        Vec::new()
    } else {
        refresh::parse_provider_models(body, &target.provider_id)?
    };
    let mut seen: BTreeSet<String> = models.iter().map(|model| model.id.clone()).collect();
    for mut model in parse_bare_rows(body, target)? {
        if !seen.insert(model.id.clone()) {
            continue;
        }
        if !routed_ids.contains(&model.id) && target.package.is_some() {
            synthesize_bare_route(&mut model, target);
        }
        models.push(model);
    }
    if models.is_empty() {
        return Err(LlmError::Catalog {
            message: "provider model list contained no usable ids".to_owned(),
        });
    }
    models.sort_by(|left, right| left.id.cmp(&right.id));
    Ok(models)
}

fn provider_list_missing_data() -> LlmError {
    LlmError::Catalog {
        message: "provider model list has no `data` array".to_owned(),
    }
}

fn is_chat_kind(object: &Map<String, Value>) -> bool {
    let kind = object.get("type").and_then(Value::as_str).unwrap_or("chat");
    matches!(kind, "chat" | "decision" | "image")
}

fn row_has_route(object: &Map<String, Value>) -> bool {
    object
        .get("api")
        .and_then(Value::as_object)
        .is_some_and(|api| api.values().any(api_entry_has_package))
}

fn api_entry_has_package(entry: &Value) -> bool {
    entry
        .get("sdk")
        .and_then(Value::as_object)
        .is_some_and(|sdk| {
            ["aisdk", "opencodeai"].iter().any(|key| {
                sdk.get(*key)
                    .and_then(Value::as_str)
                    .is_some_and(|package| !package.is_empty())
            })
        })
}

fn synthesize_bare_route(model: &mut ModelInfo, target: &DiscoveryTarget) {
    let Some(package) = target.package.as_deref() else {
        return;
    };
    model.package = Some(package.to_owned());
    model.protocol = protocol_for(package);
    if model.name.is_empty() {
        model.id.clone_into(&mut model.name);
    }
    set_base_url(model, &target.base_url);
    let defaults = Limit::default();
    if model.limit.context == 0 {
        model.limit.context = defaults.context;
    }
    if model.limit.output == 0 {
        model.limit.output = defaults.output;
    }
    model.capabilities.tools = true;
    crate::registry::builtin_registry().infer_and_synthesize_variants(model, Some(package));
}

fn set_base_url(model: &mut ModelInfo, base_url: &str) {
    let settings = model.settings.get_or_insert_with(Default::default);
    Arc::make_mut(settings).insert("baseURL".to_owned(), Value::String(base_url.to_owned()));
}

fn parse_bare_rows(body: &str, target: &DiscoveryTarget) -> Result<Vec<ModelInfo>, LlmError> {
    let value: Value = serde_json::from_str(body).map_err(|error| LlmError::Catalog {
        message: format!("provider model list is not JSON: {error}"),
    })?;
    let Some(rows) = value.get("data").and_then(Value::as_array) else {
        return Err(provider_list_missing_data());
    };
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for row in rows {
        let Some(object) = row.as_object() else {
            continue;
        };
        let Some(id) = object
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if !is_chat_kind(object) || !seen.insert(id) {
            continue;
        }
        let mut model = ModelInfo::default_for(&target.provider_id, id);
        if let Some(name) = object
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            name.clone_into(&mut model.name);
        }
        model.kind = object
            .get("type")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .or_else(|| Some("chat".to_owned()));
        model.canonical = object
            .get("canonical_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
        model.time.released = object
            .get("release_date")
            .and_then(Value::as_str)
            .map_or(0, parse_release_date);
        models.push(model);
    }
    Ok(models)
}

// ---------------------------------------------------------------------------
// OpenRouter discovery
// ---------------------------------------------------------------------------

pub(super) fn parse_openrouter(
    body: &str,
    target: &DiscoveryTarget,
) -> Result<Vec<ModelInfo>, LlmError> {
    let package = target
        .package
        .as_deref()
        .unwrap_or(DEFAULT_OPENROUTER_PACKAGE);
    refresh::parse_openrouter_shaped(
        body,
        &target.provider_id,
        &target.base_url,
        package,
        "openrouter",
    )
}

// ---------------------------------------------------------------------------
// Anthropic discovery
// ---------------------------------------------------------------------------

pub(super) fn parse_anthropic(
    body: &str,
    target: &DiscoveryTarget,
) -> Result<Vec<ModelInfo>, LlmError> {
    let value: Value = serde_json::from_str(body).map_err(|error| LlmError::Catalog {
        message: format!("anthropic model list is not JSON: {error}"),
    })?;
    let Some(rows) = value.get("data").and_then(Value::as_array) else {
        return Err(LlmError::Catalog {
            message: "anthropic model list has no `data` array".to_owned(),
        });
    };
    let package = target
        .package
        .as_deref()
        .unwrap_or(DEFAULT_ANTHROPIC_PACKAGE);
    let base_url = inference_base_url(target);
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for row in rows {
        if row.get("type").and_then(Value::as_str) != Some("model") {
            continue;
        }
        let Some(id) = row
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
        else {
            continue;
        };
        if !seen.insert(id) {
            continue;
        }
        let mut model = ModelInfo::default_for(&target.provider_id, id);
        if let Some(name) = row
            .get("display_name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            name.clone_into(&mut model.name);
        }
        model.package = Some(package.to_owned());
        model.protocol = Protocol::AnthropicMessages;
        model.time.released = created_at_ms(row.get("created_at"));
        set_base_url(&mut model, &base_url);
        crate::registry::builtin_registry()
            .infer_and_synthesize_variants(&mut model, Some(package));
        models.push(model);
    }
    if models.is_empty() {
        return Err(LlmError::Catalog {
            message: "anthropic model list contained no usable ids".to_owned(),
        });
    }
    Ok(models)
}

fn created_at_ms(value: Option<&Value>) -> i64 {
    match value {
        Some(Value::String(text)) => parse_release_date(text),
        Some(Value::Number(number)) => number.as_i64().map_or(0, |raw| {
            if raw > 0 && raw < 100_000_000_000 {
                raw.saturating_mul(1000)
            } else {
                raw
            }
        }),
        _ => 0,
    }
}

// ---------------------------------------------------------------------------
// Gemini discovery
// ---------------------------------------------------------------------------

pub(super) fn parse_gemini(
    body: &str,
    target: &DiscoveryTarget,
) -> Result<Vec<ModelInfo>, LlmError> {
    let value: Value = serde_json::from_str(body).map_err(|error| LlmError::Catalog {
        message: format!("gemini model list is not JSON: {error}"),
    })?;
    let Some(rows) = value.get("models").and_then(Value::as_array) else {
        return Err(LlmError::Catalog {
            message: "gemini model list has no `models` array".to_owned(),
        });
    };
    let package = target.package.as_deref().unwrap_or(DEFAULT_GEMINI_PACKAGE);
    let mut seen = BTreeSet::new();
    let mut models = Vec::new();
    for row in rows {
        let Some(raw_name) = row.get("name").and_then(Value::as_str) else {
            continue;
        };
        let id = raw_name.strip_prefix("models/").unwrap_or(raw_name);
        if id.is_empty() || !seen.insert(id) {
            continue;
        }
        let supports_generate = row
            .get("supportedGenerationMethods")
            .and_then(Value::as_array)
            .is_some_and(|methods| {
                methods
                    .iter()
                    .filter_map(Value::as_str)
                    .any(|method| method == "generateContent")
            });
        if !supports_generate {
            continue;
        }
        let mut model = ModelInfo::default_for(&target.provider_id, id);
        if let Some(name) = row
            .get("displayName")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            name.clone_into(&mut model.name);
        }
        model.package = Some(package.to_owned());
        model.protocol = Protocol::Gemini;
        if let Some(context) = row
            .get("inputTokenLimit")
            .and_then(Value::as_u64)
            .filter(|limit| *limit > 0)
        {
            model.limit.context = context;
        }
        if let Some(output) = row
            .get("outputTokenLimit")
            .and_then(Value::as_u64)
            .filter(|limit| *limit > 0)
        {
            model.limit.output = output;
        }
        set_base_url(&mut model, &target.base_url);
        crate::registry::builtin_registry()
            .infer_and_synthesize_variants(&mut model, Some(package));
        models.push(model);
    }
    if models.is_empty() {
        return Err(LlmError::Catalog {
            message: "gemini model list contained no usable ids".to_owned(),
        });
    }
    Ok(models)
}
