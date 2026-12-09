//! `Google Antigravity` quota projection: the account refresh and the window
//! summary built from it.

use oc_antigravity::{AccountStatusSummary, populate_hub_quota_groups};
use oc_llm::{ProviderRateLimit, QuotaCapability};

use crate::AppState;

use super::types::{ProviderLocalUsage, ProviderQuotaEntry, QuotaWindowEntry};

pub(super) struct AntigravityFetchData {
    pub(super) accounts: Vec<AccountStatusSummary>,
    pub(super) warnings: Vec<String>,
    pub(super) updated_at_ms: Option<i64>,
    pub(super) error: Option<String>,
}

pub(super) async fn refresh_antigravity_if_needed(
    state: &AppState,
    force_refresh: bool,
) -> Option<AntigravityFetchData> {
    let svc = state.antigravity()?;
    // Only usable accounts are worth an upstream refresh: a pool holding a
    // single disabled/revoked account must not be probed at all.
    if force_refresh && svc.has_usable_accounts() {
        return match svc.refresh_quotas_and_models().await {
            Ok(report) => Some(AntigravityFetchData {
                accounts: report.accounts,
                warnings: report.warnings,
                updated_at_ms: Some(report.updated_at),
                error: None,
            }),
            Err(err) => {
                let fallback_accounts = svc.list_accounts_status().unwrap_or_default();
                Some(AntigravityFetchData {
                    accounts: fallback_accounts,
                    warnings: Vec::new(),
                    updated_at_ms: None,
                    error: Some(err.to_string()),
                })
            }
        };
    }

    let mut accounts = svc.list_accounts_status().unwrap_or_default();
    let discovered: Vec<_> = svc
        .cached_discovered_models()
        .models
        .into_values()
        .collect();
    if !discovered.is_empty() {
        let usable_count = accounts
            .iter()
            .filter(|a| a.enabled && !a.revoked && !a.verification_required)
            .count();
        for acc in &mut accounts {
            let is_primary_or_only = usable_count == 1 || acc.active_claude || acc.active_gemini;
            if is_primary_or_only
                && let Some(ref mut quota) = acc.quota
                && !quota.groups.keys().any(|k| k.starts_with("pool:"))
            {
                populate_hub_quota_groups(&mut quota.groups, &discovered);
            }
        }
    }
    let newest = accounts
        .iter()
        .filter_map(|acc| acc.quota.as_ref().map(|q| q.updated_at))
        .max();
    Some(AntigravityFetchData {
        accounts,
        warnings: Vec::new(),
        updated_at_ms: newest,
        error: None,
    })
}

pub(super) fn build_antigravity_entry(
    provider_id: String,
    name: String,
    connected: bool,
    ag_refresh: Option<&AntigravityFetchData>,
    rate_limit: Option<ProviderRateLimit>,
    local_usage: Option<ProviderLocalUsage>,
) -> ProviderQuotaEntry {
    let capability = QuotaCapability::LiveApi;
    let capability_note = Some(
        "Fetches live Cloud Code Assist model pool quotas dynamically per connected Google account."
            .to_owned(),
    );

    let Some(ag) = ag_refresh else {
        return ProviderQuotaEntry {
            provider_id,
            name,
            connected: false,
            connection_source: "none".to_owned(),
            capability,
            capability_note,
            status: "unavailable".to_owned(),
            fetched_at_ms: None,
            cached: None,
            has_management_key: None,
            management_key_source: None,
            key_label: None,
            rate_limit_rule: None,
            windows: Vec::new(),
            balances: Vec::new(),
            spend_summary: None,
            rate_limit,
            accounts: Vec::new(),
            keys: Vec::new(),
            local_usage,
            warnings: Vec::new(),
            error: None,
        };
    };

    let usable = ag
        .accounts
        .iter()
        .filter(|acc| acc.enabled && !acc.revoked && !acc.verification_required)
        .count();
    let windows = antigravity_summary_windows(&ag.accounts);
    let status = if ag.error.is_some() {
        "error"
    } else if usable == 0 {
        "not_connected"
    } else if !ag.warnings.is_empty() {
        "partial"
    } else {
        "ok"
    }
    .to_owned();

    ProviderQuotaEntry {
        provider_id,
        name,
        // A pool of disabled/revoked/verification-blocked accounts is not a
        // connection, even though `accounts` is non-empty.
        connected: connected && usable > 0,
        connection_source: if usable == 0 {
            "none".to_owned()
        } else {
            "oauth".to_owned()
        },
        capability,
        capability_note,
        status,
        fetched_at_ms: ag.updated_at_ms,
        cached: None,
        has_management_key: None,
        management_key_source: None,
        key_label: ag
            .accounts
            .iter()
            .filter(|a| a.enabled && !a.revoked && !a.verification_required)
            .find(|a| a.active_claude || a.active_gemini)
            .and_then(|a| a.email.clone()),
        rate_limit_rule: None,
        windows,
        balances: Vec::new(),
        spend_summary: None,
        rate_limit,
        accounts: ag.accounts.clone(),
        keys: Vec::new(),
        local_usage,
        warnings: ag.warnings.clone(),
        error: ag.error.clone(),
    }
}

pub(super) async fn antigravity_acp_entry(
    state: &AppState,
    force_refresh: bool,
) -> Option<ProviderQuotaEntry> {
    refresh_antigravity_acp_entry_data(state, force_refresh).await
}

async fn refresh_antigravity_acp_entry_data(
    state: &AppState,
    force_refresh: bool,
) -> Option<ProviderQuotaEntry> {
    let acp = state.antigravity_acp()?;
    let mut status = acp.status().await;
    if force_refresh
        && status.signed_in
        && let Ok(fresh) = acp.refresh_usage().await
    {
        status.usage = Some(fresh);
    }
    if !status.signed_in && status.usage.is_none() {
        return None;
    }
    let usage = status.usage.as_ref();
    let fetched_at_ms =
        usage.and_then(|u| oc_antigravity::acp::outcome::parse_rfc3339_utc_ms(&u.checked_at));
    let windows: Vec<QuotaWindowEntry> = usage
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
                        .and_then(oc_antigravity::acp::outcome::parse_rfc3339_utc_ms),
                    reset_label: w.resets_at.clone(),
                })
                .collect()
        })
        .unwrap_or_default();

    let report_status = if !status.signed_in {
        "not_connected"
    } else if usage.is_some_and(|u| u.available) {
        "ok"
    } else {
        "unavailable"
    }
    .to_owned();

    Some(ProviderQuotaEntry {
        provider_id: "antigravity-acp".to_owned(),
        name: "Google Antigravity (ACP)".to_owned(),
        connected: status.signed_in,
        connection_source: if status.signed_in {
            "acp".to_owned()
        } else {
            "none".to_owned()
        },
        capability: QuotaCapability::LiveApi,
        capability_note: Some(
            "Reads official `agy usage --json` buckets inside an isolated ACP profile.".to_owned(),
        ),
        status: report_status,
        fetched_at_ms,
        cached: Some(!force_refresh),
        has_management_key: None,
        management_key_source: None,
        key_label: status.version.map(|v| format!("agy {v}")),
        rate_limit_rule: None,
        windows,
        balances: Vec::new(),
        spend_summary: None,
        rate_limit: None,
        accounts: Vec::new(),
        keys: Vec::new(),
        local_usage: None,
        warnings: Vec::new(),
        error: usage.and_then(|u| (!u.available).then(|| u.message.clone()).flatten()),
    })
}

/// Percent windows across the pool's **usable** accounts.
///
fn antigravity_group_rank(k: &str) -> usize {
    const ORDER: [&str; 4] = ["claude", "gemini-pro", "gemini-flash", "gemini-cli"];
    if k.starts_with("pool:claude") || k == "claude" {
        0
    } else if k.starts_with("pool:gemini-4-argon") {
        1
    } else if k.starts_with("pool:gemini-4") {
        2
    } else if k.starts_with("pool:gemini") {
        3
    } else {
        ORDER
            .iter()
            .position(|known| known == &k)
            .map_or(5, |pos| 4 + pos)
    }
}

/// Only enabled, non-revoked, non-verification-blocked accounts can produce
/// windows; a pool whose every account is unusable yields none rather than
/// reporting the quota of an account the user cannot use. When dynamic `pool:*`
/// buckets discovered from `/v1internal:fetchAvailableModels` are present on an
/// account, they are emitted directly (using their API-derived `label`) and the
/// coarse legacy `claude` / `gemini-pro` / `gemini-flash` rollup keys are skipped.
fn antigravity_summary_windows(accounts: &[AccountStatusSummary]) -> Vec<QuotaWindowEntry> {
    let mut usable: Vec<&AccountStatusSummary> = accounts
        .iter()
        .filter(|acc| acc.enabled && !acc.revoked && !acc.verification_required)
        .collect();
    if usable.is_empty() {
        return Vec::new();
    }
    usable.sort_by_key(|acc| (!(acc.active_claude || acc.active_gemini), acc.index));
    let multi_account = usable
        .iter()
        .filter(|acc| acc.quota.as_ref().is_some_and(|q| !q.groups.is_empty()))
        .count()
        > 1;

    let mut windows = Vec::new();
    for account in usable {
        let Some(quota) = &account.quota else {
            continue;
        };
        let has_dynamic_pools = quota.groups.keys().any(|k| k.starts_with("pool:"));
        let mut keys: Vec<String> = quota
            .groups
            .keys()
            .filter(|k| {
                !has_dynamic_pools
                    || !matches!(k.as_str(), "claude" | "gemini-pro" | "gemini-flash")
            })
            .cloned()
            .collect();
        keys.sort_by(|a, b| {
            antigravity_group_rank(a)
                .cmp(&antigravity_group_rank(b))
                .then_with(|| a.cmp(b))
        });

        let account_prefix = multi_account.then(|| {
            account
                .email
                .as_deref()
                .or(account.label.as_deref())
                .unwrap_or(&account.id)
        });

        for group in keys {
            let Some(snap) = quota.groups.get(&group) else {
                continue;
            };
            let remaining_pct = snap.remaining_fraction.map(|frac| {
                let pct = if frac <= 1.0 { frac * 100.0 } else { frac };
                pct.clamp(0.0, 100.0)
            });
            let used_pct = snap
                .used_percent
                .map(|pct| pct.clamp(0.0, 100.0))
                .or_else(|| remaining_pct.map(|rem| (100.0 - rem).clamp(0.0, 100.0)));
            let remaining_pct =
                remaining_pct.or_else(|| used_pct.map(|used| (100.0 - used).clamp(0.0, 100.0)));

            let base_label = snap
                .label
                .clone()
                .unwrap_or_else(|| antigravity_group_label(&group));
            let label = match account_prefix {
                Some(prefix) => format!("{base_label} ({prefix})"),
                None => base_label,
            };
            let id = if multi_account {
                format!("{}:{group}", account.id)
            } else {
                group.clone()
            };

            windows.push(QuotaWindowEntry {
                id,
                label,
                group_key: Some(antigravity_group_key(&group)),
                unit: "percent".to_owned(),
                limit: Some(100.0),
                used: used_pct,
                remaining: remaining_pct,
                used_percent: used_pct,
                remaining_percent: remaining_pct,
                limited: remaining_pct.map(|rem| rem <= 0.0),
                reset_at_ms: snap.reset_time_ms,
                reset_label: None,
            });
        }
    }
    windows
}

/// Stable localization token for a quota pool group.
fn antigravity_group_key(group: &str) -> String {
    if let Some(rest) = group.strip_prefix("pool:") {
        return rest.to_owned();
    }
    match group {
        "claude" | "gemini-pro" | "gemini-flash" | "gemini-cli" => group.to_owned(),
        _ => "other".to_owned(),
    }
}

fn antigravity_group_label(group: &str) -> String {
    if let Some(rest) = group.strip_prefix("pool:") {
        return rest.to_owned();
    }
    match group {
        "claude" => "Claude / GPT-OSS Pool".to_owned(),
        "gemini-pro" => "Gemini Pro Pool".to_owned(),
        "gemini-flash" => "Gemini Flash & Hydrogen Pool".to_owned(),
        "gemini-cli" => "Gemini CLI Pool".to_owned(),
        other => other.to_owned(),
    }
}
