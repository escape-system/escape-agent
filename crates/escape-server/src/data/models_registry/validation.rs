// ---------------------------------------------------------------------------
// Validation and merge
// ---------------------------------------------------------------------------

use escape_llm::Catalog;
use escape_types::ApiError;
use serde_json::{Map, Value, json};

use crate::AppState;

use super::MAX_CHAIN;
use super::wire::{ModelsPatch, QuotaRulePatch};

pub(super) fn validate_model_refs(
    state: &AppState,
    catalog: &Catalog,
    patch: &ModelsPatch,
) -> Result<(), ApiError> {
    // Bounded collections: a chain longer than `MAX_CHAIN` is refused rather
    // than silently truncated, so the file and the registry echo always agree.
    if let Some(chain) = &patch.chain
        && chain.len() > MAX_CHAIN
    {
        return Err(chain_too_long(chain.len()));
    }
    if let Some(chains) = &patch.chains {
        for (agent, chain) in chains {
            if let Some(chain) = chain
                && chain.len() > MAX_CHAIN
            {
                return Err(chain_too_long(chain.len()).with("agent", json!(agent)));
            }
        }
    }
    validate_policy_bounds(patch)?;
    let mut references: Vec<&str> = Vec::new();
    if let Some(chain) = &patch.chain {
        references.extend(chain.iter().map(String::as_str));
    }
    if let Some(chains) = &patch.chains {
        for chain in chains.values().flatten() {
            references.extend(chain.iter().map(String::as_str));
        }
    }
    if let Some(notes) = &patch.notes {
        references.extend(
            notes
                .iter()
                .filter_map(|(reference, value)| value.as_ref().map(|_| reference.as_str())),
        );
    }
    if let Some(agent_notes) = &patch.agent_notes {
        for notes in agent_notes.values().flatten() {
            references.extend(
                notes
                    .iter()
                    .filter_map(|(reference, value)| value.as_ref().map(|_| reference.as_str())),
            );
        }
    }
    if let Some(hidden) = &patch.hidden {
        references.extend(hidden.iter().map(String::as_str));
    }
    if let Some(favorites) = &patch.favorites {
        references.extend(favorites.iter().map(String::as_str));
    }
    if let Some(pricing) = &patch.pricing {
        references.extend(
            pricing
                .iter()
                .filter_map(|(reference, value)| value.as_ref().map(|_| reference.as_str())),
        );
    }
    if let Some(quota) = &patch.quota
        && let Some(models) = &quota.models
    {
        references.extend(
            models
                .iter()
                .filter_map(|(reference, value)| value.as_ref().map(|_| reference.as_str())),
        );
    }
    for reference in references {
        let resolved = catalog.resolve(reference).is_ok()
            || state
                .antigravity()
                .is_some_and(|service| service.resolve_catalog_model(catalog, reference).is_some())
            || state
                .antigravity_acp()
                .is_some_and(|acp| acp.resolve_catalog_model(catalog, reference).is_some());
        if !resolved {
            // docs/02-protocol.md and docs/14-config-permissions.md freeze this
            // as `400 InvalidRequestError`; the status table has no 422.
            return Err(ApiError::new(
                400,
                "InvalidRequestError",
                format!("invalid_model: {reference}"),
            )
            .with("model", json!(reference)));
        }
    }
    Ok(())
}

fn validate_policy_bounds(patch: &ModelsPatch) -> Result<(), ApiError> {
    if let Some(fallback) = &patch.fallback {
        if let Some(on) = &fallback.on {
            for entry in on {
                let text = entry.trim();
                if !matches!(
                    text,
                    "empty_response" | "transport" | "rate_limit" | "quota" | "model_unavailable"
                ) {
                    return Err(ApiError::new(
                        400,
                        "InvalidRequestError",
                        format!("invalid fallback.on class: {entry}"),
                    ));
                }
            }
        }
        if let Some(hops) = fallback.max_hops
            && hops > 5
        {
            return Err(ApiError::new(
                400,
                "InvalidRequestError",
                format!("fallback.maxHops must be in 0..=5, got {hops}"),
            ));
        }
    }
    if let Some(quota) = &patch.quota {
        if let Some(rule) = &quota.default {
            validate_quota_rule("default", rule)?;
        }
        if let Some(models) = &quota.models {
            for (reference, rule) in models {
                if let Some(rule) = rule {
                    validate_quota_rule(&format!("models.{reference}"), rule)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_quota_rule(scope: &str, rule: &QuotaRulePatch) -> Result<(), ApiError> {
    if let Some(Some(cost)) = rule.max_cost_usd
        && (!cost.is_finite() || cost < 0.0)
    {
        return Err(ApiError::new(
            400,
            "InvalidRequestError",
            format!("models.quota.{scope}.maxCostUsd must be a non-negative number, got {cost}"),
        ));
    }
    Ok(())
}

/// One chain longer than [`MAX_CHAIN`] entries.
fn chain_too_long(len: usize) -> ApiError {
    // Same tagged error as an unknown ref: the body is well formed but one of
    // its refs cannot be honoured (docs/02-protocol.md has no 422).
    ApiError::new(
        400,
        "InvalidRequestError",
        format!("models chain has {len} entries; the limit is {MAX_CHAIN}"),
    )
}

/// Convert the typed patch into the canonical config shapes of
/// `docs/14-config-permissions.md` (`fallback`/`quota` `snake_case`, `pricing`
/// `camelCase` inside the entry).
pub(super) fn patch_to_config(patch: &ModelsPatch) -> Value {
    let mut object = Map::new();
    if let Some(chain) = &patch.chain {
        object.insert("chain".to_owned(), json!(chain));
    }
    if let Some(chains) = &patch.chains {
        let mut map = Map::new();
        for (agent, chain) in chains {
            map.insert(
                agent.clone(),
                chain.as_ref().map_or(Value::Null, |list| json!(list)),
            );
        }
        object.insert("chains".to_owned(), Value::Object(map));
    }
    if let Some(fallback) = &patch.fallback {
        let mut value = Map::new();
        if let Some(on) = &fallback.on {
            value.insert("on".to_owned(), json!(on));
        }
        if let Some(max_hops) = fallback.max_hops {
            value.insert("max_hops".to_owned(), json!(max_hops));
        }
        object.insert("fallback".to_owned(), Value::Object(value));
    }
    if let Some(notes) = &patch.notes {
        object.insert("notes".to_owned(), nullable_notes_value(notes));
    }
    if let Some(agent_notes) = &patch.agent_notes {
        let mut outer = Map::new();
        for (agent, notes) in agent_notes {
            let value = notes.as_ref().map_or(Value::Null, nullable_notes_value);
            outer.insert(agent.clone(), value);
        }
        object.insert("agent_notes".to_owned(), Value::Object(outer));
    }
    if let Some(hidden) = &patch.hidden {
        object.insert("hidden".to_owned(), json!(hidden));
    }
    if let Some(favorites) = &patch.favorites {
        object.insert("favorites".to_owned(), json!(favorites));
    }
    if let Some(pricing) = &patch.pricing {
        let mut value = Map::new();
        for (reference, entry) in pricing {
            let Some(entry) = entry else {
                value.insert(reference.clone(), Value::Null);
                continue;
            };
            let mut item = Map::new();
            item.insert("input".to_owned(), json!(entry.input));
            item.insert("output".to_owned(), json!(entry.output));
            if let Some(read) = entry.cache_read {
                item.insert("cacheRead".to_owned(), json!(read));
            }
            if let Some(write) = entry.cache_write {
                item.insert("cacheWrite".to_owned(), json!(write));
            }
            value.insert(reference.clone(), Value::Object(item));
        }
        object.insert("pricing".to_owned(), Value::Object(value));
    }
    if let Some(quota) = &patch.quota {
        let mut value = Map::new();
        if let Some(reserve) = quota.reserve_percent {
            value.insert("reserve_percent".to_owned(), json!(reserve));
        }
        if let Some(window) = quota.window_hours {
            value.insert("window_hours".to_owned(), json!(window));
        }
        if let Some(rule) = &quota.default {
            value.insert("default".to_owned(), rule_value(rule));
        }
        if let Some(models) = &quota.models {
            let mut map = Map::new();
            for (reference, rule) in models {
                map.insert(
                    reference.clone(),
                    rule.as_ref().map_or(Value::Null, rule_value),
                );
            }
            value.insert("models".to_owned(), Value::Object(map));
        }
        object.insert("quota".to_owned(), Value::Object(value));
    }
    Value::Object(object)
}

fn nullable_notes_value(notes: &super::wire::NullableNotesMap) -> Value {
    let mut map = Map::new();
    for (reference, note) in notes {
        map.insert(
            reference.clone(),
            note.as_ref().map_or(Value::Null, |text| json!(text)),
        );
    }
    Value::Object(map)
}

fn rule_value(rule: &QuotaRulePatch) -> Value {
    let mut map = Map::new();
    match rule.max_cost_usd {
        Some(Some(cost)) => {
            map.insert("max_cost_usd".to_owned(), json!(cost));
        }
        Some(None) => {
            map.insert("max_cost_usd".to_owned(), Value::Null);
        }
        None => {}
    }
    match rule.max_requests {
        Some(Some(requests)) => {
            map.insert("max_requests".to_owned(), json!(requests));
        }
        Some(None) => {
            map.insert("max_requests".to_owned(), Value::Null);
        }
        None => {}
    }
    Value::Object(map)
}

/// Recursive merge: objects merge key-by-key, everything else replaces, `null`
/// removes a key.
pub(super) fn deep_merge(base: &Value, patch: &Value) -> Value {
    match (base, patch) {
        (Value::Object(base), Value::Object(patch)) => {
            let mut merged = base.clone();
            for (key, value) in patch {
                if value.is_null() {
                    merged.remove(key);
                } else if let Some(current) = merged.get(key) {
                    merged.insert(key.clone(), deep_merge(current, value));
                } else {
                    merged.insert(key.clone(), value.clone());
                }
            }
            Value::Object(merged)
        }
        _ => patch.clone(),
    }
}
