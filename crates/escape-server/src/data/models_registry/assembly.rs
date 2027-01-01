// ---------------------------------------------------------------------------
// Assembly
// ---------------------------------------------------------------------------

use std::collections::{BTreeMap, HashMap, HashSet};

use escape_llm::ModelInfo;
use serde_json::Value;

use crate::AppState;
use crate::data::model::{
    available_provider_ids_with_credentials, filtered_catalog_models,
    has_direct_google_access_with_credentials, load_credentials,
};
use crate::data::{require_catalog, require_config};
use crate::error::ErrorResponse;

use super::config::{ParsedModels, normalize_model_ref};
use super::usage::{model_usage_since, session_scope};
use super::wire::{
    ModelQuota, ModelUsage, QuotaRule, RegistryBody, RegistryHealth, RegistryKeyHealth,
    RegistryModel, RegistryUnavailable, RegistryUsage,
};
use super::{MAX_MODELS, USAGE_WINDOW_HOURS, UsageAccum};

/// The `models` block the registry should describe.
///
/// This reads the live [`escape_config::ConfigService`] cell, which
/// `PUT /api/config/models` replaces in place ([`ConfigService::set_models`]),
/// so a PUT is visible to the very next GET without a restart. External edits to
/// the config file are NOT picked up here: they land on the next process start
/// (`ConfigService::refresh_models_from_disk` is only called on demand).
pub(super) fn effective_models(state: &AppState) -> Result<Value, ErrorResponse> {
    Ok(require_config(state)?.models_section())
}

#[allow(clippy::too_many_lines)]
pub(super) async fn build_registry(
    state: &AppState,
    session_id: Option<&str>,
    include_usage: bool,
) -> Result<RegistryBody, ErrorResponse> {
    let catalog = require_catalog(state)?;
    let models_config = effective_models(state)?;
    let parsed = ParsedModels::parse(&models_config);
    // Read through the same policy the runtime spawns with, so the warning can
    // never disagree with which classes actually advance the chain.
    let policy = escape_runtime::models_policy(require_config(state)?);
    let fallback_disabled = policy.fallback().disabled_by_config();

    let credentials = load_credentials(state).await;
    let available = available_provider_ids_with_credentials(state, catalog.as_ref(), &credentials);
    let direct_google =
        has_direct_google_access_with_credentials(state, catalog.as_ref(), &credentials);
    let (filtered_models, _) =
        filtered_catalog_models(state, catalog.as_ref(), &available, direct_google);
    let mut infos: Vec<&ModelInfo> = filtered_models.iter().collect();
    infos.sort_by(|a, b| {
        a.provider_id
            .cmp(&b.provider_id)
            .then_with(|| a.name.cmp(&b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    infos.truncate(MAX_MODELS);

    let now = escape_types::now_millis();
    // Runtime health, keyed variant-insensitively (`provider/id`, lowercased,
    // '.' -> '-') exactly like `escape_llm::ModelHealth` itself.
    let health = state
        .model_health()
        .map(|health| health.entries(now))
        .unwrap_or_default();
    let mut health_map = HashMap::with_capacity(health.len());
    for (seen, entry) in &health {
        health_map.entry(seen.as_str()).or_insert(entry);
    }
    let health_key = |reference: &str| -> String {
        reference
            .split_once('#')
            .map_or(reference, |(base, _)| base)
            .to_ascii_lowercase()
            .replace('.', "-")
    };
    let unavailable_of = |reference: &str| -> Option<RegistryUnavailable> {
        let key = health_key(reference);
        health_map
            .get(key.as_str())
            .map(|entry| RegistryUnavailable {
                until_ms: entry.until_ms,
                kind: entry.kind.as_str().to_owned(),
                message: entry.message.clone(),
            })
    };
    let scope = match session_id {
        Some(id) => Some(session_scope(state, id).await?),
        None => None,
    };
    // The echo window follows `models.quota.window_hours` when configured and
    // defaults to 120 h; per-model quota budgets keep their own 5 h default.
    let usage_hours = parsed.quota.window_hours.unwrap_or(USAGE_WINDOW_HOURS);
    // `?usage=0` skips the rollup entirely for the first paint. The quota pass
    // below is independent and stays: `quota.used*` must be correct either way.
    let usage = if include_usage {
        model_usage_since(state, now - usage_hours * 3_600_000, scope.as_deref()).await?
    } else {
        BTreeMap::new()
    };
    let quota_usage = if parsed.quota.has_budget() {
        let window = parsed.quota.effective_window_hours();
        Some(model_usage_since(state, now - window * 3_600_000, scope.as_deref()).await?)
    } else {
        None
    };
    let reserve_percent = parsed.quota.effective_reserve_percent();
    let key_health = state
        .key_pool()
        .map(|pool| pool.entries(now))
        .unwrap_or_default();

    let normalize_usage = |map: &BTreeMap<(String, String), UsageAccum>| {
        let mut by_norm: HashMap<String, UsageAccum> = HashMap::with_capacity(map.len());
        for ((pid, mid), row) in map {
            let key = normalize_model_ref(&format!("{pid}/{mid}"));
            let total = by_norm.entry(key).or_default();
            total.requests += row.requests;
            total.tokens_input += row.tokens_input;
            total.tokens_output += row.tokens_output;
            total.tokens_reasoning += row.tokens_reasoning;
            total.cost_usd += row.cost_usd;
        }
        by_norm
    };
    let usage_by_norm = normalize_usage(&usage);
    let quota_usage_by_norm = quota_usage.as_ref().map(normalize_usage);
    let quota_rules_by_norm = parsed.quota.normalized_rules();
    let mut pricing_by_norm = HashMap::with_capacity(parsed.pricing.len());
    for (key, entry) in &parsed.pricing {
        pricing_by_norm
            .entry(normalize_model_ref(key))
            .or_insert(*entry);
    }
    let mut notes_by_norm: HashMap<String, &str> = HashMap::with_capacity(parsed.notes.len());
    for (key, note) in &parsed.notes {
        notes_by_norm
            .entry(normalize_model_ref(key))
            .or_insert(note.as_str());
    }
    let hidden_norm: HashSet<String> = parsed
        .hidden
        .iter()
        .map(|entry| normalize_model_ref(entry))
        .collect();
    let favorites_norm: HashSet<String> = parsed
        .favorites
        .iter()
        .map(|entry| normalize_model_ref(entry))
        .collect();

    let mut models = Vec::with_capacity(infos.len());
    for info in infos {
        let reference = format!("{}/{}", info.provider_id, info.id);
        let norm = normalize_model_ref(&reference);
        let accum = usage_by_norm.get(&norm).copied().unwrap_or_default();
        let quota = parsed
            .quota
            .rule_with_index(&reference, &norm, &quota_rules_by_norm)
            .map(|rule| {
                let used = quota_usage_by_norm
                    .as_ref()
                    .and_then(|map| map.get(&norm).copied())
                    .unwrap_or_default();
                model_quota(rule, used, reserve_percent)
            });
        let cost = parsed
            .pricing
            .get(&reference)
            .or_else(|| pricing_by_norm.get(&norm))
            .map_or_else(|| info.cost.as_ref().clone(), |entry| entry.cost());
        let note = parsed
            .notes
            .get(&reference)
            .map(String::as_str)
            .or_else(|| notes_by_norm.get(&norm).copied())
            .map(str::trim)
            .filter(|note| !note.is_empty())
            .map(str::to_owned);
        let is_hidden = parsed.hidden.contains(&reference) || hidden_norm.contains(&norm);
        let is_favorite = parsed.favorites.contains(&reference) || favorites_norm.contains(&norm);
        models.push(RegistryModel {
            visible: !is_hidden,
            favorite: is_favorite,
            provider_id: info.provider_id.as_str().to_owned(),
            id: info.id.as_str().to_owned(),
            name: info.name.as_str().to_owned(),
            variants: info
                .variants
                .iter()
                .map(|variant| variant.id.as_str().to_owned())
                .collect(),
            cost,
            limit: info.limit,
            note,
            usage: (!accum.is_empty()).then(|| ModelUsage {
                requests: accum.requests,
                tokens_input: accum.tokens_input,
                tokens_output: accum.tokens_output,
                tokens_reasoning: accum.tokens_reasoning,
                cost_usd: round_cents(accum.cost_usd),
                window_hours: usage_hours,
            }),
            quota,
            unavailable: unavailable_of(&reference),
        });
    }

    let mut total_cost_usd = 0.0;
    let mut total_requests = 0;
    for accum in usage.values() {
        total_cost_usd += accum.cost_usd;
        total_requests += accum.requests;
    }

    Ok(RegistryBody {
        models,
        chain: parsed.chain,
        chains: parsed.chains,
        fallback: parsed.fallback,
        fallback_disabled,
        agent_notes: parsed.agent_notes,
        quota: parsed.quota.to_wire(),
        usage: RegistryUsage {
            window_hours: usage_hours,
            total_cost_usd: round_cents(total_cost_usd),
            total_requests,
        },
        model_health: health
            .iter()
            .map(|(reference, entry)| {
                let (provider_id, id) = reference
                    .split_once('/')
                    .map_or((reference.as_str(), ""), |(provider, id)| (provider, id));
                RegistryHealth {
                    provider_id: provider_id.to_owned(),
                    id: id.to_owned(),
                    reference: reference.clone(),
                    until_ms: entry.until_ms,
                    kind: entry.kind.as_str().to_owned(),
                    message: entry.message.clone(),
                }
            })
            .collect(),
        key_health: key_health
            .into_iter()
            .map(|entry| RegistryKeyHealth {
                provider_id: entry.provider,
                credential_id: entry.credential_id,
                until_ms: entry.until_ms,
                kind: entry.kind.as_str().to_owned(),
                failures: entry.failures,
            })
            .collect(),
    })
}

#[allow(clippy::cast_precision_loss, clippy::cast_sign_loss)]
fn model_quota(rule: QuotaRule, used: UsageAccum, reserve_percent: i64) -> ModelQuota {
    // Matches `escape_runtime::subagent::settings::QuotaPolicy::evaluate` identically:
    // usable cap is `max * (100 - reserve) / 100`, integer arithmetic guards
    // request reserve boundaries against IEEE-754 rounding, zero caps deny
    // immediately, and `remainingPercent` reports % of the usable cap (min across
    // cost and requests when both are configured).
    let clamped_reserve = reserve_percent.clamp(0, 100) as u128;
    let paid_percent = 100_u128.saturating_sub(clamped_reserve);
    let usable_fraction = (paid_percent as f64) / 100.0;

    let cost_cap = rule.max_cost_usd.map(|max| max * usable_fraction);
    let cost_denied = cost_cap.is_some_and(|cap| used.cost_usd >= cap);
    let cost_percent = cost_cap.map(|cap| {
        if cap <= 0.0 {
            0.0
        } else {
            (((cap - used.cost_usd) / cap) * 100.0).clamp(0.0, 100.0)
        }
    });

    let used_requests = u64::try_from(used.requests.max(0)).unwrap_or(u64::MAX);
    let (requests_denied, requests_percent) = match rule.max_requests {
        Some(max) => {
            let max_u64 = u64::try_from(max.max(0)).unwrap_or(u64::MAX);
            let denied = u128::from(used_requests) * 100 >= u128::from(max_u64) * paid_percent;
            let usable_cap = u64::try_from((u128::from(max_u64) * paid_percent).div_ceil(100))
                .unwrap_or(u64::MAX);
            let pct = if usable_cap == 0 {
                0.0
            } else {
                ((usable_cap.saturating_sub(used_requests) as f64) / (usable_cap as f64)) * 100.0
            };
            (denied, Some(pct.clamp(0.0, 100.0)))
        }
        None => (false, None),
    };

    let remaining_percent = match (cost_percent, requests_percent) {
        (Some(cost), Some(requests)) => Some(cost.min(requests)),
        (cost, requests) => cost.or(requests),
    }
    .map(round_tenth);
    ModelQuota {
        max_cost_usd: rule.max_cost_usd,
        max_requests: rule.max_requests,
        used_cost_usd: round_cents(used.cost_usd),
        used_requests: used.requests,
        remaining_percent,
        limited: cost_denied || requests_denied,
    }
}

fn round_cents(value: f64) -> f64 {
    (value * 100.0).round() / 100.0
}

fn round_tenth(value: f64) -> f64 {
    (value * 10.0).round() / 10.0
}
