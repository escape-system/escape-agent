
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
            model.name = crate::catalog::SharedStr::intern(name);
        }
        model.package = Some(crate::catalog::SharedStr::intern(package));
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
            model.name = crate::catalog::SharedStr::intern(name);
        }
        model.package = Some(crate::catalog::SharedStr::intern(package));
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
