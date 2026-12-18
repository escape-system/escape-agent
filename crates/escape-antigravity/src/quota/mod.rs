//! Cloud Code Assist quota & tier inspection (`/v1internal:fetchAvailableModels` &
//! `/v1internal:retrieveUserQuota`), plus model discovery metadata parsing.

mod hub;
mod time;

#[cfg(test)]
mod tests;

pub use hub::populate_hub_quota_groups;
pub use time::parse_rfc3339_ms;

use crate::constants::{AntigravityEndpoints, HeaderStyle, headers_for_style};
use crate::error::Result;
use crate::storage::{CachedAccountQuota, QuotaGroupSnapshot};
use crate::version::VersionTracker;
use hub::fetch_hub_quota;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Model metadata discovered live from `/v1internal:fetchAvailableModels`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiscoveredModelInfo {
    /// Raw Cloud Code Assist model ID (e.g. `claude-sonnet-4-6`, `gemini-3.1-pro-high`).
    pub id: String,
    /// Optional upstream display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    /// Context limit reported by upstream, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Maximum output tokens reported by upstream, if present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u64>,
    /// Whether upstream advertises reasoning/thinking support.
    #[serde(default)]
    pub supports_thinking: bool,
    /// Remaining quota fraction reported for this model (`0.0..=1.0`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_fraction: Option<f64>,
    /// Quota reset timestamp in epoch ms, if reported.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reset_time_ms: Option<i64>,
}

/// Complete quota + model discovery result for one Antigravity account.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct AccountQuotaFetch {
    /// Cached quota summary grouped into `claude`, `gemini-pro`, `gemini-flash`, `gemini-cli`,
    /// plus `gemini-cli:<model_id>` groups for per-model Gemini CLI buckets.
    pub cached_quota: CachedAccountQuota,
    /// Individual models discovered from `/v1internal:fetchAvailableModels`.
    pub discovered_models: Vec<DiscoveredModelInfo>,
    /// Non-fatal fetch warning if one of the endpoints failed.
    pub warning: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FetchAvailableModelsResponse {
    #[serde(default)]
    pub(super) models: BTreeMap<String, UpstreamModelEntry>,
    #[serde(default)]
    pub(super) agent_model_sorts: Vec<UpstreamAgentModelSort>,
    #[serde(default)]
    pub(super) grouped_models: BTreeMap<String, UpstreamGroupedModel>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpstreamAgentModelSort {
    #[serde(default)]
    pub(super) groups: Vec<UpstreamAgentModelGroup>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpstreamAgentModelGroup {
    #[serde(default)]
    pub(super) model_ids: Vec<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpstreamGroupedModel {
    #[serde(default)]
    pub(super) display_name: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpstreamModelEntry {
    #[serde(default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    pub(super) max_tokens: Option<u64>,
    #[serde(default)]
    pub(super) max_output_tokens: Option<u64>,
    #[serde(default)]
    pub(super) supports_thinking: Option<bool>,
    #[serde(default)]
    pub(super) disabled: Option<bool>,
    #[serde(default)]
    pub(super) quota_info: Option<UpstreamQuotaInfo>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UpstreamQuotaInfo {
    #[serde(default)]
    pub(super) remaining_fraction: Option<f64>,
    #[serde(default)]
    pub(super) reset_time: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RetrieveUserQuotaResponse {
    #[serde(default)]
    buckets: Vec<GeminiCliQuotaBucket>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GeminiCliQuotaBucket {
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    reset_time: Option<String>,
}

/// Fetch Antigravity Hub models & quota groups + optional Gemini CLI bucket quota.
pub async fn fetch_account_quota(
    client: &reqwest::Client,
    endpoints: &AntigravityEndpoints,
    version: &VersionTracker,
    access_token: &str,
    project_id: Option<&str>,
    now_ms: i64,
) -> Result<AccountQuotaFetch> {
    let hub_version = version.current();
    let mut groups: BTreeMap<String, QuotaGroupSnapshot> = BTreeMap::new();
    let mut discovered_models = Vec::new();
    let mut warnings = Vec::new();

    fetch_hub_quota(
        client,
        endpoints,
        &hub_version,
        access_token,
        &mut groups,
        &mut discovered_models,
        &mut warnings,
    )
    .await;

    if let Some(pid) = project_id.filter(|s| !s.trim().is_empty()) {
        fetch_gemini_cli_quota(
            client,
            endpoints,
            &hub_version,
            access_token,
            pid,
            &mut groups,
            &mut warnings,
        )
        .await;
    }

    Ok(AccountQuotaFetch {
        cached_quota: CachedAccountQuota {
            updated_at: now_ms,
            groups,
        },
        discovered_models,
        warning: (!warnings.is_empty()).then(|| warnings.join("; ")),
    })
}

async fn fetch_gemini_cli_quota(
    client: &reqwest::Client,
    endpoints: &AntigravityEndpoints,
    hub_version: &str,
    access_token: &str,
    project_id: &str,
    groups: &mut BTreeMap<String, QuotaGroupSnapshot>,
    warnings: &mut Vec<String>,
) {
    let cli_url = format!(
        "{}/v1internal:retrieveUserQuota",
        endpoints.gemini_cli_endpoint
    );
    let cli_headers = headers_for_style(HeaderStyle::GeminiCli, hub_version);
    let mut cli_req = client
        .post(&cli_url)
        .bearer_auth(access_token)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({ "project": project_id }));
    for (k, v) in cli_headers.to_pairs() {
        cli_req = cli_req.header(k, v);
    }

    match cli_req.send().await {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<RetrieveUserQuotaResponse>().await {
                Ok(parsed) => {
                    for bucket in parsed.buckets {
                        let Some(rem) = bucket.remaining_fraction.map(|v| v.clamp(0.0, 1.0)) else {
                            continue;
                        };
                        let reset_ms = bucket.reset_time.as_deref().and_then(parse_rfc3339_ms);
                        merge_group_snapshot(groups, "gemini-cli", rem, reset_ms);
                        // Per-model buckets stay visible so one exhausted model cannot hide
                        // the healthy ones behind the aggregate `gemini-cli` minimum.
                        if let Some(model_id) = bucket.model_id.map(|m| m.trim().to_owned())
                            && !model_id.is_empty()
                        {
                            merge_group_snapshot(
                                groups,
                                &format!("gemini-cli:{model_id}"),
                                rem,
                                reset_ms,
                            );
                        }
                    }
                }
                Err(err) => {
                    warnings.push(format!("retrieveUserQuota invalid JSON: {err}"));
                }
            }
        }
        Ok(resp) => warnings.push(format!(
            "retrieveUserQuota returned HTTP {}",
            resp.status().as_u16()
        )),
        Err(err) => warnings.push(format!("retrieveUserQuota error: {err}")),
    }
}

pub(super) fn merge_group_snapshot(
    groups: &mut BTreeMap<String, QuotaGroupSnapshot>,
    group: &str,
    remaining_fraction: f64,
    reset_time_ms: Option<i64>,
) {
    let used = ((1.0 - remaining_fraction) * 100.0).clamp(0.0, 100.0);
    groups
        .entry(group.to_owned())
        .and_modify(|existing| {
            let prev_rem = existing.remaining_fraction.unwrap_or(1.0);
            if remaining_fraction < prev_rem {
                existing.remaining_fraction = Some(remaining_fraction);
                existing.used_percent = Some(used);
                existing.reset_time_ms = reset_time_ms.or(existing.reset_time_ms);
            }
        })
        .or_insert(QuotaGroupSnapshot {
            remaining_fraction: Some(remaining_fraction),
            used_percent: Some(used),
            reset_time_ms,
            label: None,
            models: Vec::new(),
        });
}
