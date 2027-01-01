//! Antigravity ACP provider and model catalog definitions, dynamic `configOptions`
//! discovery, and ToS-safe model/thinking selection mapping.
//!
//! Never exposes consumer OAuth proxy endpoints; all execution routes through the
//! official `agy acp` harness (`ACP_PROVIDER_ID = "antigravity-acp"`).

mod builtins;
#[cfg(test)]
mod tests;

use std::borrow::Cow;
use std::collections::BTreeMap;

use escape_llm::{Catalog, Cost, Limit, ModelInfo, Protocol, ResolvedModel, Variant};
use serde_json::Value;

pub use builtins::{ACP_PROVIDER_ID, ACP_PROVIDER_NAME, acp_catalog_models, acp_provider_info};

const TIER_SUFFIXES: &[&str] = &[
    "extra-low",
    "xhigh",
    "minimal",
    "medium",
    "high",
    "low",
    "max",
];

const TIER_ORDER: &[&str] = &[
    "extra-low",
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
];

const DISPLAY_TIER_LABELS: &[&str] = &[
    " (Extra Low)",
    " (Extra-Low)",
    " (Extra High)",
    " (Extra-High)",
    " (XHigh)",
    " (Extra)",
    " (Minimal)",
    " (Medium)",
    " (High)",
    " (Low)",
    " (Max)",
    " (Thinking)",
];

pub(crate) fn canonical_acp_model_alias(id: &str) -> Cow<'_, str> {
    if id == "gemini-helium" {
        Cow::Borrowed("gemini-4-helium")
    } else if let Some(rest) = id.strip_prefix("gemini-helium-")
        && TIER_SUFFIXES.contains(&rest)
    {
        Cow::Owned(format!("gemini-4-helium-{rest}"))
    } else {
        Cow::Borrowed(id)
    }
}

/// Inserts or updates `"antigravity-acp"` provider & models in `catalog`.
pub fn overlay_acp_catalog(catalog: &mut Catalog, discovered: &[ModelInfo]) {
    catalog.upsert_provider(acp_provider_info());
    catalog.upsert_provider_models(acp_catalog_models(discovered));
}

fn split_acp_tier(raw: &str) -> (&str, Option<&str>) {
    if raw == "gpt-oss-120b-medium" || raw == "antigravity-gpt-oss-120b-medium" {
        return (raw, None);
    }
    for suffix in TIER_SUFFIXES {
        if let Some(prefix) = raw.strip_suffix(suffix).and_then(|p| p.strip_suffix('-'))
            && !prefix.is_empty()
        {
            return (prefix, Some(suffix));
        }
    }
    (raw, None)
}

fn clean_display_name(raw_name: &str, base_id: &str, has_tier: bool) -> String {
    let mut trimmed = raw_name.trim();
    if trimmed.is_empty() {
        return base_id.to_owned();
    }
    if !has_tier {
        return trimmed.to_owned();
    }
    loop {
        let mut changed = false;
        for label in DISPLAY_TIER_LABELS {
            if let Some(prefix) = trimmed.strip_suffix(label)
                && !prefix.trim().is_empty()
            {
                trimmed = prefix.trim();
                changed = true;
                break;
            }
        }
        if !changed {
            break;
        }
    }
    trimmed.to_owned()
}

fn find_option_group<'a>(config_options: &'a [Value], targets: &[&str]) -> Option<&'a Value> {
    config_options.iter().find(|opt| {
        let id = opt.get("id").and_then(Value::as_str).unwrap_or_default();
        let cat = opt
            .get("category")
            .and_then(Value::as_str)
            .unwrap_or_default();
        targets.iter().any(|t| *t == id || *t == cat)
    })
}

/// Extracts catalog [`ModelInfo`] rows from ACP `session/new` `configOptions`.
#[must_use]
pub fn parse_acp_config_models(config_options: &[Value]) -> Vec<ModelInfo> {
    parse_acp_config_models_for(ACP_PROVIDER_ID, Some("google"), config_options)
}

/// Extracts catalog [`ModelInfo`] rows for any ACP v1 provider from `configOptions`.
#[must_use]
pub fn parse_acp_config_models_for(
    provider_id: &str,
    canonical_vendor: Option<&str>,
    config_options: &[Value],
) -> Vec<ModelInfo> {
    let Some(group) = find_option_group(config_options, &["model"]) else {
        return Vec::new();
    };
    let Some(options) = group.get("options").and_then(Value::as_array) else {
        return Vec::new();
    };
    let thought_variants: Vec<String> = find_option_group(
        config_options,
        &["thought_level", "thinking_level", "reasoning_effort"],
    )
    .and_then(|g| g.get("options").and_then(Value::as_array))
    .map(|arr| {
        arr.iter()
            .filter_map(|o| o.get("value").and_then(Value::as_str).map(str::to_owned))
            .collect()
    })
    .unwrap_or_default();

    let mut folded: BTreeMap<String, (String, Vec<String>)> = BTreeMap::new();
    let mut order: Vec<String> = Vec::new();
    for item in options {
        let Some(raw_val) = item.get("value").and_then(Value::as_str).map(str::trim) else {
            continue;
        };
        if raw_val.is_empty() {
            continue;
        }
        let raw_name = item.get("name").and_then(Value::as_str).unwrap_or(raw_val);
        let (base_id, tier) = split_acp_tier(raw_val);
        let entry = folded.entry(base_id.to_owned()).or_insert_with(|| {
            order.push(base_id.to_owned());
            (
                clean_display_name(raw_name, base_id, tier.is_some()),
                Vec::new(),
            )
        });
        if let Some(variant) = tier
            && !entry.1.iter().any(|existing| existing == variant)
        {
            entry.1.push(variant.to_owned());
        }
    }

    order
        .into_iter()
        .filter_map(|id| {
            let (name, mut variants) = folded.remove(&id)?;
            if variants.is_empty() && !thought_variants.is_empty() {
                variants.clone_from(&thought_variants);
            }
            variants.sort_by_key(|v| {
                TIER_ORDER
                    .iter()
                    .position(|&t| t == v.as_str())
                    .unwrap_or(TIER_ORDER.len())
            });
            let mut info = ModelInfo::default_for(provider_id, &id);
            info.name = escape_llm::SharedStr::intern(&name);
            info.canonical = canonical_vendor
                .map(|vendor| escape_llm::SharedStr::intern(&format!("{vendor}/{id}")));
            info.package = Some(escape_llm::SharedStr::intern(provider_id));
            info.family = infer_family(&id).map(|family| escape_llm::SharedStr::intern(&family));
            info.cost = std::sync::Arc::new(vec![Cost::default()]);
            info.limit = Limit {
                context: 1_048_576,
                input: None,
                output: if id.contains("hydrogen")
                    || id.contains("neon")
                    || id.contains("carbon")
                    || id.contains("helium")
                {
                    262_144
                } else {
                    65_536
                },
            };
            info.variants = std::sync::Arc::new(
                variants
                    .into_iter()
                    .map(|v| Variant {
                        id: escape_llm::SharedStr::from(v),
                        ..Variant::default()
                    })
                    .collect(),
            );
            Some(info)
        })
        .collect()
}

fn infer_family(model_id: &str) -> Option<String> {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("claude") {
        Some("claude".to_owned())
    } else if lower.contains("gpt-oss") {
        Some("gpt-oss".to_owned())
    } else if lower.contains("gemini") {
        Some("gemini".to_owned())
    } else {
        None
    }
}

/// Strips an optional `<provider_id>/` prefix and splits any `#variant` suffix.
#[must_use]
pub fn normalize_provider_model_id<'a>(
    provider_id: &str,
    raw: &'a str,
) -> (&'a str, Option<&'a str>) {
    let trimmed = raw.trim();
    let stripped = trimmed
        .strip_prefix(provider_id)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(trimmed);
    match stripped.split_once('#') {
        Some((id, var)) => (
            id.trim(),
            Some(var.trim()).filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default")),
        ),
        None => (stripped, None),
    }
}

/// Strips optional `antigravity-acp/` and legacy `antigravity-` prefixes.
#[must_use]
pub fn normalize_acp_model_id(raw: &str) -> (&str, Option<&str>) {
    let (id_part, variant) = normalize_provider_model_id(ACP_PROVIDER_ID, raw);
    let clean = id_part.strip_prefix("antigravity-").unwrap_or(id_part);
    (clean, variant)
}

/// Resolves `"antigravity-acp/<model>[#variant]"` against `base_catalog` + ACP catalog.
#[must_use]
pub fn resolve_acp_catalog_model(
    base_catalog: &Catalog,
    discovered: &[ModelInfo],
    reference: &str,
) -> Option<ResolvedModel> {
    let provider = base_catalog
        .provider(ACP_PROVIDER_ID)
        .cloned()
        .unwrap_or_else(acp_provider_info);
    resolve_provider_catalog_model(
        base_catalog,
        provider,
        &acp_catalog_models(discovered),
        reference,
    )
}

/// Resolves `"<provider_id>/<model>[#variant]"` against `base_catalog` and a
/// provider's discovered model list.
#[must_use]
pub fn resolve_provider_catalog_model(
    base_catalog: &Catalog,
    default_provider: escape_llm::ProviderInfo,
    models: &[ModelInfo],
    reference: &str,
) -> Option<ResolvedModel> {
    let provider_id = default_provider.id.clone();
    let trimmed = reference.trim();
    let suffix = trimmed
        .strip_prefix(provider_id.as_str())
        .and_then(|rest| rest.strip_prefix('/'))?;
    let (raw_clean_id, variant) = if provider_id == ACP_PROVIDER_ID {
        normalize_acp_model_id(suffix)
    } else {
        normalize_provider_model_id(&provider_id, suffix)
    };
    let clean_id = if provider_id == ACP_PROVIDER_ID {
        canonical_acp_model_alias(raw_clean_id)
    } else {
        Cow::Borrowed(raw_clean_id)
    };

    let mut overlay = Catalog::from_snapshot("{}").ok()?;
    let provider = base_catalog
        .provider(&provider_id)
        .cloned()
        .unwrap_or(default_provider);
    overlay.upsert_provider(provider);
    overlay.upsert_provider_models(models.to_vec());

    let normalized_ref = match variant {
        Some(v) => format!("{provider_id}/{clean_id}#{v}"),
        None => format!("{provider_id}/{clean_id}"),
    };
    if let Ok(resolved) = overlay.resolve(&normalized_ref) {
        return Some(resolved);
    }
    let (base_id, tier) = split_acp_tier(&clean_id);
    let tiered_ref = match variant.or(tier) {
        Some(v) => format!("{provider_id}/{base_id}#{v}"),
        None => format!("{provider_id}/{base_id}"),
    };
    overlay.resolve(&tiered_ref).ok()
}

/// Computes `(configId, value)` pairs for `session/set_config_option` from a
/// selected model id and optional variant against live ACP `configOptions`.
#[must_use]
pub fn select_acp_model_configs(
    config_options: &[Value],
    requested_model: &str,
    requested_variant: Option<&str>,
) -> Vec<(String, String)> {
    select_provider_model_configs(
        ACP_PROVIDER_ID,
        config_options,
        requested_model,
        requested_variant,
    )
}

/// Provider-parameterized variant of [`select_acp_model_configs`] for any ACP v1 driver.
#[must_use]
pub fn select_provider_model_configs(
    provider_id: &str,
    config_options: &[Value],
    requested_model: &str,
    requested_variant: Option<&str>,
) -> Vec<(String, String)> {
    let (clean_id, inline_var) = if provider_id == ACP_PROVIDER_ID {
        normalize_acp_model_id(requested_model)
    } else {
        normalize_provider_model_id(provider_id, requested_model)
    };
    let variant = requested_variant
        .map(str::trim)
        .filter(|v| !v.is_empty() && !v.eq_ignore_ascii_case("default"))
        .or(inline_var);

    let mut changes = Vec::new();
    if let Some(model_group) = find_option_group(config_options, &["model"]) {
        let config_id = model_group
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("model")
            .to_owned();
        let current = model_group.get("currentValue").and_then(Value::as_str);
        let options: Vec<&str> = model_group
            .get("options")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(|o| o.get("value").and_then(Value::as_str))
                    .collect()
            })
            .unwrap_or_default();

        let canonical_id = if provider_id == ACP_PROVIDER_ID {
            canonical_acp_model_alias(clean_id)
        } else {
            Cow::Borrowed(clean_id)
        };
        let mut candidates = Vec::new();
        let push_candidates = |out: &mut Vec<String>, id: &str| {
            if let Some(var) = variant {
                out.push(format!("{id}-{var}"));
            }
            out.push(id.to_owned());
            out.push(format!("{id}-high"));
            out.push(format!("{id}-xhigh"));
            out.push(format!("{id}-medium"));
            out.push(format!("{id}-low"));
        };
        push_candidates(&mut candidates, &canonical_id);
        if canonical_id != clean_id {
            push_candidates(&mut candidates, clean_id);
        }

        let chosen = if options.is_empty() {
            Some(canonical_id.into_owned())
        } else {
            candidates
                .iter()
                .find_map(|cand| {
                    options
                        .iter()
                        .find(|opt| opt == &cand)
                        .map(|s| (*s).to_owned())
                })
                .or_else(|| {
                    candidates.iter().find_map(|cand| {
                        options
                            .iter()
                            .find(|opt| opt.eq_ignore_ascii_case(cand))
                            .map(|s| (*s).to_owned())
                    })
                })
        };
        if let Some(value) = chosen
            && current != Some(value.as_str())
        {
            changes.push((config_id, value));
        }
    }

    if let Some(var) = variant
        && let Some(thought_group) = find_option_group(
            config_options,
            &["thought_level", "thinking_level", "reasoning_effort"],
        )
    {
        let config_id = thought_group
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or("thought_level")
            .to_owned();
        let current = thought_group.get("currentValue").and_then(Value::as_str);
        let supported = thought_group
            .get("options")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter()
                    .any(|o| o.get("value").and_then(Value::as_str) == Some(var))
            });
        if supported && current != Some(var) {
            changes.push((config_id, var.to_owned()));
        }
    }

    changes
}

/// Converts a model id + optional variant into a synthetic [`ResolvedModel`]
/// when neither the static catalog nor builtins contain a dynamic id.
#[must_use]
pub fn fallback_resolved_model(model_id: &str, variant: Option<&str>) -> ResolvedModel {
    provider_fallback_resolved_model(acp_provider_info(), model_id, variant)
}

/// Provider-parameterized variant of [`fallback_resolved_model`].
#[must_use]
pub fn provider_fallback_resolved_model(
    provider: escape_llm::ProviderInfo,
    model_id: &str,
    variant: Option<&str>,
) -> ResolvedModel {
    let provider_id = provider.id.clone();
    let info = ModelInfo::default_for(&provider_id, model_id);
    ResolvedModel {
        provider,
        model: info,
        variant: variant.map(|id| Variant {
            id: escape_llm::SharedStr::intern(id),
            ..Variant::default()
        }),
        protocol: Protocol::Unsupported,
        base_url: String::new(),
        reference: match variant {
            Some(v) => format!("{provider_id}/{model_id}#{v}"),
            None => format!("{provider_id}/{model_id}"),
        },
    }
}
