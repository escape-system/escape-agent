//! Antigravity Hub model discovery (`/v1internal:fetchAvailableModels`) and dynamic pool grouping.

use super::{
    DiscoveredModelInfo, FetchAvailableModelsResponse, merge_group_snapshot, parse_rfc3339_ms,
};
use crate::accounts::canonical_quota_model_id;
use crate::constants::{AntigravityEndpoints, HeaderStyle, headers_for_style};
use crate::storage::QuotaGroupSnapshot;
use std::collections::BTreeMap;

pub(super) async fn fetch_hub_quota(
    client: &reqwest::Client,
    endpoints: &AntigravityEndpoints,
    hub_version: &str,
    access_token: &str,
    groups: &mut BTreeMap<String, QuotaGroupSnapshot>,
    discovered_models: &mut Vec<DiscoveredModelInfo>,
    warnings: &mut Vec<String>,
) {
    let hub_url = format!(
        "{}/v1internal:fetchAvailableModels",
        endpoints.antigravity_endpoint
    );
    let hub_headers = headers_for_style(HeaderStyle::Antigravity, hub_version);
    let mut hub_req = client
        .post(&hub_url)
        .bearer_auth(access_token)
        .header("Content-Type", "application/json")
        .json(&serde_json::json!({}));
    for (k, v) in hub_headers.to_pairs() {
        hub_req = hub_req.header(k, v);
    }

    match hub_req.send().await {
        Ok(resp) if resp.status().is_success() => {
            match resp.json::<FetchAvailableModelsResponse>().await {
                Ok(parsed) => {
                    let mut ordered_agent_ids: Vec<String> = Vec::new();
                    for sort in &parsed.agent_model_sorts {
                        for grp in &sort.groups {
                            for mid in &grp.model_ids {
                                if !ordered_agent_ids.contains(mid) {
                                    ordered_agent_ids.push(mid.clone());
                                }
                            }
                        }
                    }
                    let has_agent_sorts = !ordered_agent_ids.is_empty();
                    let mut candidate_ids: Vec<String> = if has_agent_sorts {
                        ordered_agent_ids
                    } else {
                        parsed.models.keys().cloned().collect()
                    };
                    // Also include any tiered member of `groupedModels` whose group or sibling is present.
                    if has_agent_sorts {
                        for k in parsed.models.keys() {
                            let base = canonical_quota_model_id(k);
                            if parsed.grouped_models.contains_key(&base)
                                && !candidate_ids.contains(k)
                            {
                                candidate_ids.push(k.clone());
                            }
                        }
                    }

                    for id in candidate_ids {
                        let Some(entry) = parsed.models.get(&id) else {
                            continue;
                        };
                        if entry.disabled.unwrap_or(false)
                            || is_skipped_quota_model(&id, entry.display_name.as_deref())
                        {
                            continue;
                        }
                        let rem = entry
                            .quota_info
                            .as_ref()
                            .and_then(|q| q.remaining_fraction)
                            .map(|v| v.clamp(0.0, 1.0));
                        let reset_ms = entry
                            .quota_info
                            .as_ref()
                            .and_then(|q| q.reset_time.as_deref())
                            .and_then(parse_rfc3339_ms);

                        if let Some(group) = classify_hub_quota_group(&id)
                            && let Some(r) = rem
                        {
                            merge_group_snapshot(groups, group, r, reset_ms);
                        }

                        let base_id = canonical_quota_model_id(&id);
                        let display_name = entry.display_name.clone().or_else(|| {
                            parsed
                                .grouped_models
                                .get(&base_id)
                                .and_then(|g| g.display_name.clone())
                        });

                        discovered_models.push(DiscoveredModelInfo {
                            id,
                            display_name,
                            max_tokens: entry.max_tokens,
                            max_output_tokens: entry.max_output_tokens,
                            supports_thinking: entry.supports_thinking.unwrap_or(false),
                            remaining_fraction: rem,
                            reset_time_ms: reset_ms,
                        });
                    }
                    populate_hub_quota_groups(groups, discovered_models);
                }
                Err(err) => {
                    warnings.push(format!("fetchAvailableModels invalid JSON: {err}"));
                }
            }
        }
        Ok(resp) => warnings.push(format!(
            "fetchAvailableModels returned HTTP {}",
            resp.status().as_u16()
        )),
        Err(err) => warnings.push(format!("fetchAvailableModels error: {err}")),
    }
}

pub(super) fn classify_hub_quota_group(model_id: &str) -> Option<&'static str> {
    let lower = model_id.to_ascii_lowercase();
    if lower.contains("claude") {
        Some("claude")
    } else if lower.contains("gemini")
        && (lower.contains("flash") || lower.contains("hydrogen") || lower.contains("helium"))
    {
        Some("gemini-flash")
    } else if lower.contains("gemini") {
        Some("gemini-pro")
    } else {
        None
    }
}

const DISPLAY_TIER_SUFFIXES: &[&str] = &[
    " (Minimal)",
    " (Low)",
    " (Medium)",
    " (High)",
    " (XHigh)",
    " (Extra High)",
    " (Extra-High)",
    " (Extra)",
    " (Thinking)",
];

fn is_skipped_quota_model(raw_id: &str, display_name: Option<&str>) -> bool {
    raw_id.ends_with("-disabled")
        || raw_id.starts_with("chat_")
        || raw_id.starts_with("tab_")
        || raw_id.ends_with("-tiered")
        || raw_id.contains("-tiered-")
        || raw_id.ends_with("-sonar")
        || raw_id.ends_with("-image")
        || (display_name.is_none() && raw_id.contains("image"))
}

fn clean_quota_model_label(base_id: &str, display_name: Option<&str>) -> String {
    if let Some(raw) = display_name.map(str::trim).filter(|s| !s.is_empty()) {
        let mut cleaned = raw;
        for suffix in DISPLAY_TIER_SUFFIXES {
            if let Some(stripped) = cleaned.strip_suffix(suffix) {
                cleaned = stripped.trim();
            }
        }
        if !cleaned.is_empty() {
            return cleaned.to_owned();
        }
    }
    base_id.to_owned()
}

fn summarize_bucket_labels(labels: &[String]) -> String {
    match labels.len() {
        0 => "Antigravity Pool".to_owned(),
        1 => labels[0].clone(),
        2 => format!("{} / {}", labels[0], labels[1]),
        3 => format!("{} / {} / {}", labels[0], labels[1], labels[2]),
        n => format!("{} / {} (+{})", labels[0], labels[1], n - 2),
    }
}

/// Derive dynamic quota pools directly from the live `/v1internal:fetchAvailableModels`
/// entries without relying on a hardcoded 3-pool list.
///
/// Tier variants of the same base model collapse to `canonical_quota_model_id`, and base
/// models that share the same `(coarse_family, remaining_bp, reset_time_ms)` (when
/// `reset_time_ms` is present) coalesce into one dynamic `pool:<id>` entry carrying its
/// human-readable `label` and `models` list. Models with distinct quota limits or reset
/// times (such as `Gemini 4 Argon` vs `Gemini 4 Hydrogen`) automatically form separate
/// quota pools.
pub fn populate_hub_quota_groups(
    groups: &mut BTreeMap<String, QuotaGroupSnapshot>,
    models: &[DiscoveredModelInfo],
) {
    struct BaseModelQuota {
        id: String,
        label: String,
        remaining: f64,
        reset_time_ms: Option<i64>,
    }

    let mut base_models: BTreeMap<String, BaseModelQuota> = BTreeMap::new();
    for info in models {
        if is_skipped_quota_model(&info.id, info.display_name.as_deref()) {
            continue;
        }
        let Some(rem) = info.remaining_fraction.map(|v| v.clamp(0.0, 1.0)) else {
            continue;
        };
        let base_id = canonical_quota_model_id(&info.id);
        if base_id.is_empty() {
            continue;
        }
        let label = clean_quota_model_label(&base_id, info.display_name.as_deref());
        base_models
            .entry(base_id.clone())
            .and_modify(|existing| {
                if rem < existing.remaining {
                    existing.remaining = rem;
                }
                if existing.reset_time_ms.is_none() {
                    existing.reset_time_ms = info.reset_time_ms;
                }
            })
            .or_insert(BaseModelQuota {
                id: base_id,
                label,
                remaining: rem,
                reset_time_ms: info.reset_time_ms,
            });
    }

    // Group base models that share the same family + live quota state + reset timestamp.
    // When `reset_time_ms` is absent, keep each base model in its own bucket so unrelated
    // models are never merged by guesswork.
    let mut buckets: BTreeMap<(String, i64, Option<i64>, String), Vec<BaseModelQuota>> =
        BTreeMap::new();
    for (_, bm) in base_models {
        let family = if bm.id.contains("claude") || bm.id.contains("gpt-oss") {
            "claude".to_owned()
        } else if bm.id.contains("gemini") {
            "gemini".to_owned()
        } else {
            bm.id.clone()
        };
        #[allow(clippy::cast_possible_truncation)]
        let rem_bp = (bm.remaining * 1000.0).round() as i64;
        let disambiguator = if bm.reset_time_ms.is_some() {
            String::new()
        } else {
            bm.id.clone()
        };
        buckets
            .entry((family, rem_bp, bm.reset_time_ms, disambiguator))
            .or_default()
            .push(bm);
    }

    for ((_, _, reset_time_ms, _), entries) in buckets {
        let Some(first) = entries.first() else {
            continue;
        };
        let min_rem = entries
            .iter()
            .map(|e| e.remaining)
            .fold(first.remaining, f64::min);
        let used = ((1.0 - min_rem) * 100.0).clamp(0.0, 100.0);
        let model_ids: Vec<String> = entries.iter().map(|e| e.id.clone()).collect();
        let mut unique_labels: Vec<String> = Vec::new();
        for e in &entries {
            if !unique_labels.contains(&e.label) {
                unique_labels.push(e.label.clone());
            }
        }
        let label = summarize_bucket_labels(&unique_labels);
        let key = format!("pool:{}", first.id);
        groups.insert(
            key,
            QuotaGroupSnapshot {
                remaining_fraction: Some(min_rem),
                used_percent: Some(used),
                reset_time_ms,
                label: Some(label),
                models: model_ids,
            },
        );
    }
}
