//! Per-key rate-limit, local-usage, partner-credential, env-key, and ACP-profile joins
//! for `/api/quotas`.

use std::collections::BTreeMap;

use escape_antigravity::acp::{AcpProfileSnapshot, AntigravityAuthMethod, AntigravityUsageReport};
use escape_config::ConfigService;
use escape_llm::{
    Catalog, ENV_KEY_ID, KeyHealthEntry, ProviderQuotaProbeResult, ProviderRateLimit,
};
use escape_store::CredentialRow;
use serde_json::Value;

use crate::AppState;

use super::types::{
    EnvKeyStatus, ProviderKeyEntry, ProviderLocalUsage, ProviderQuotaEntry, QuotaWindowEntry,
    UsageSnapshot, probe_status,
};

#[derive(Debug, Default)]
pub(super) struct RateLimitIndex {
    pub(super) by_provider: BTreeMap<String, ProviderRateLimit>,
    pub(super) by_key: BTreeMap<(String, String), ProviderRateLimit>,
}

pub(super) fn collect_rate_limits(state: &AppState) -> RateLimitIndex {
    let mut index = RateLimitIndex::default();
    let Some(llm) = state.llm() else {
        return index;
    };
    for item in llm.rate_limits() {
        let cred = item.credential_id.clone().unwrap_or_default();
        if !cred.is_empty() {
            index
                .by_key
                .insert((item.provider_id.clone(), cred), item.clone());
        }
        let replace_provider = match index.by_provider.get(&item.provider_id) {
            Some(prev) => item.observed_at_ms >= prev.observed_at_ms,
            None => true,
        };
        if replace_provider {
            index.by_provider.insert(item.provider_id.clone(), item);
        }
    }
    index
}

fn active_env_var_names(
    provider_id: &str,
    catalog: Option<&Catalog>,
    config: Option<&ConfigService>,
) -> Vec<String> {
    let configured_env = config
        .map(escape_config::ConfigService::merged)
        .as_ref()
        .and_then(|m| m.pointer(&format!("/providers/{provider_id}/env")))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        });
    let names = configured_env.unwrap_or_else(|| {
        catalog
            .and_then(|cat| cat.provider(provider_id))
            .map(|p| p.env.clone())
            .unwrap_or_default()
    });
    names
        .into_iter()
        .filter(|name| std::env::var(name).is_ok_and(|v| !v.trim().is_empty()))
        .collect()
}

fn credential_source(row: &CredentialRow, is_partner: bool) -> String {
    if is_partner {
        return "partner".to_owned();
    }
    match row.value.get("type").and_then(Value::as_str) {
        Some("oauth") => "oauth".to_owned(),
        _ => "credential".to_owned(),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn attach_provider_details(
    state: &AppState,
    now_ms: i64,
    catalog: Option<&Catalog>,
    config: Option<&ConfigService>,
    providers: &mut [ProviderQuotaEntry],
    key_probes: &BTreeMap<(String, String), (ProviderQuotaProbeResult, bool)>,
    rate_limits: &RateLimitIndex,
    usage: &UsageSnapshot,
) {
    let Some(store) = state.store() else {
        return;
    };
    let health = state
        .key_pool()
        .map(|pool| pool.entries(now_ms))
        .unwrap_or_default();

    for entry in providers.iter_mut() {
        let provider_key = entry.provider_id.trim().to_ascii_lowercase();
        let env_names = active_env_var_names(&entry.provider_id, catalog, config);
        if !env_names.is_empty() {
            let env_cool = health.iter().find(|item| {
                item.provider == provider_key && item.credential_id.as_deref().is_none()
            });
            let env_rl = rate_limits
                .by_key
                .get(&(entry.provider_id.clone(), ENV_KEY_ID.to_owned()))
                .cloned();
            let env_usage = usage
                .key_windows
                .get(&(entry.provider_id.clone(), ENV_KEY_ID.to_owned()))
                .cloned();
            entry.env_key = Some(EnvKeyStatus {
                env_names,
                limited: env_cool.is_some(),
                cooldown_until_ms: env_cool.map(|c| c.until_ms),
                kind: env_cool.map(|c| c.kind.as_str().to_owned()),
                failures: env_cool.map(|c| c.failures),
                rate_limit: env_rl,
                local_usage: env_usage,
            });
        }

        if entry.provider_id == "antigravity-acp" {
            // ACP multi-profile keys are populated directly from `AntigravityAcpManager`.
            enrich_existing_keys(&mut entry.keys, &entry.provider_id, rate_limits, usage);
            continue;
        }

        let (rows, is_partner) = match store.credential_pool(&entry.provider_id).await {
            Ok(rows) if !rows.is_empty() => (rows, false),
            Ok(_) if entry.provider_id == "opencode-go" => {
                match store.credential_pool("opencode").await {
                    Ok(partner_rows) => (partner_rows, true),
                    Err(error) => {
                        tracing::warn!(%error, provider = "opencode", "could not read partner credential pool");
                        continue;
                    }
                }
            }
            Ok(rows) => (rows, false),
            Err(error) => {
                tracing::warn!(%error, provider = %entry.provider_id, "could not read credential pool");
                continue;
            }
        };

        let probe_provider_id = if is_partner {
            "opencode"
        } else {
            entry.provider_id.as_str()
        };
        entry.keys = rows
            .into_iter()
            .map(|row| {
                let cooling = health.iter().find(|item| {
                    item.provider == provider_key
                        && item.credential_id.as_deref() == Some(row.id.as_str())
                });
                let cache_key = (probe_provider_id.to_owned(), row.id.clone());
                let (used_cost_usd, used_requests) = usage
                    .keys
                    .get(&(entry.provider_id.clone(), row.id.clone()))
                    .or_else(|| usage.keys.get(&cache_key))
                    .copied()
                    .unwrap_or((0.0, 0));
                let local_usage = usage
                    .key_windows
                    .get(&(entry.provider_id.clone(), row.id.clone()))
                    .or_else(|| usage.key_windows.get(&cache_key))
                    .cloned();
                let rate_limit = rate_limits
                    .by_key
                    .get(&(entry.provider_id.clone(), row.id.clone()))
                    .cloned();
                let probe = key_probes.get(&cache_key);
                let source = credential_source(&row, is_partner);
                build_provider_key_entry(
                    row.id,
                    row.label,
                    Some(source),
                    row.active,
                    cooling,
                    used_cost_usd,
                    used_requests,
                    rate_limit,
                    local_usage,
                    probe,
                )
            })
            .collect();
    }
}

fn enrich_existing_keys(
    keys: &mut [ProviderKeyEntry],
    provider_id: &str,
    rate_limits: &RateLimitIndex,
    usage: &UsageSnapshot,
) {
    for key in keys.iter_mut() {
        let lookup = (provider_id.to_owned(), key.credential_id.clone());
        if let Some((cost, reqs)) = usage.keys.get(&lookup).copied() {
            key.used_cost_usd = cost;
            key.used_requests = reqs;
        }
        if key.local_usage.is_none() {
            key.local_usage = usage.key_windows.get(&lookup).cloned();
        }
        if key.rate_limit.is_none() {
            key.rate_limit = rate_limits.by_key.get(&lookup).cloned();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn build_provider_key_entry(
    credential_id: String,
    label: String,
    source: Option<String>,
    active: bool,
    cooling: Option<&KeyHealthEntry>,
    used_cost_usd: f64,
    used_requests: u64,
    rate_limit: Option<ProviderRateLimit>,
    local_usage: Option<ProviderLocalUsage>,
    probe: Option<&(ProviderQuotaProbeResult, bool)>,
) -> ProviderKeyEntry {
    ProviderKeyEntry {
        credential_id,
        label,
        source,
        active,
        limited: cooling.is_some(),
        cooldown_until_ms: cooling.map(|item| item.until_ms),
        kind: cooling.map(|item| item.kind.as_str().to_owned()),
        failures: cooling.map(|item| item.failures),
        used_cost_usd,
        used_requests,
        rate_limit,
        local_usage,
        status: probe.map(|(p, _)| probe_status(p)),
        fetched_at_ms: probe.map(|(p, _)| p.fetched_at_ms),
        cached: probe.map(|(_, cached)| *cached),
        windows: probe
            .map(|(p, _)| p.windows.iter().map(QuotaWindowEntry::from_probe).collect())
            .unwrap_or_default(),
        balances: probe.map(|(p, _)| p.balances.clone()).unwrap_or_default(),
        spend_summary: probe.and_then(|(p, _)| p.spend_summary.clone()),
        warnings: probe.map(|(p, _)| p.warnings.clone()).unwrap_or_default(),
        error: probe.and_then(|(p, _)| p.error.clone()),
    }
}

fn acp_auth_method_suffix(method: AntigravityAuthMethod) -> &'static str {
    match method {
        AntigravityAuthMethod::OAuthPersonal => "Google OAuth",
        AntigravityAuthMethod::OAuthBusiness => "Workspace OAuth",
        AntigravityAuthMethod::GeminiApiKey => "Gemini API Key",
        AntigravityAuthMethod::AgentPlatform => "Agent Platform",
    }
}

pub(super) fn acp_usage_windows(usage: Option<&AntigravityUsageReport>) -> Vec<QuotaWindowEntry> {
    usage
        .map(|u| {
            u.windows
                .iter()
                .map(|w| QuotaWindowEntry {
                    id: w.id.clone(),
                    label: w.label.clone(),
                    group_key: Some(format!("acp:{:?}", w.kind).to_ascii_lowercase()),
                    unit: "percent".to_owned(),
                    limit: Some(100.0),
                    used: Some(w.used_percent),
                    remaining: Some((100.0 - w.used_percent).clamp(0.0, 100.0)),
                    used_percent: Some(w.used_percent),
                    remaining_percent: Some((100.0 - w.used_percent).clamp(0.0, 100.0)),
                    limited: Some(w.used_percent >= 100.0),
                    reset_at_ms: w
                        .resets_at
                        .as_deref()
                        .and_then(escape_antigravity::acp::outcome::parse_rfc3339_utc_ms),
                    reset_label: w.resets_at.clone(),
                })
                .collect()
        })
        .unwrap_or_default()
}

pub(super) fn acp_profile_keys(profiles: &[AcpProfileSnapshot]) -> Vec<ProviderKeyEntry> {
    let mut keys: Vec<ProviderKeyEntry> = profiles
        .iter()
        .map(|prof| {
            let base_label = prof
                .label
                .as_deref()
                .filter(|s| !s.trim().is_empty())
                .unwrap_or(&prof.id);
            let label = format!(
                "{base_label} · {}",
                acp_auth_method_suffix(prof.auth_method)
            );
            let usage = prof.usage.as_ref();
            let status = if prof.signed_in {
                usage.map(|rep| if rep.available { "ok" } else { "unavailable" }.to_owned())
            } else {
                Some("no_api_key".to_owned())
            };
            let error = usage.and_then(|u| (!u.available).then(|| u.message.clone()).flatten());
            let fetched_at_ms = usage.and_then(|u| {
                escape_antigravity::acp::outcome::parse_rfc3339_utc_ms(&u.checked_at)
            });
            ProviderKeyEntry {
                credential_id: prof.id.clone(),
                label,
                source: Some("acp".to_owned()),
                active: prof.active,
                limited: prof.cooldown_until_ms.is_some(),
                cooldown_until_ms: prof.cooldown_until_ms,
                kind: prof.cooldown_reason.clone(),
                failures: (prof.failures > 0).then_some(prof.failures),
                used_cost_usd: 0.0,
                used_requests: 0,
                rate_limit: None,
                local_usage: None,
                status,
                fetched_at_ms,
                cached: None,
                windows: acp_usage_windows(usage),
                balances: Vec::new(),
                spend_summary: None,
                warnings: Vec::new(),
                error,
            }
        })
        .collect();
    // Active profile first, mirroring stored-key rotation order.
    keys.sort_by(|a, b| {
        b.active
            .cmp(&a.active)
            .then_with(|| a.credential_id.cmp(&b.credential_id))
    });
    keys
}
