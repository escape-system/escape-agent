use reqwest::header::{ACCEPT, COOKIE, HeaderName, HeaderValue, USER_AGENT};
use reqwest::{Client, Url};
use serde_json::Value;

use super::super::time::parse_rfc3339_ms;
use super::super::util::{json_f64, origin_from_url, percent_pair};
use super::super::{ProviderQuotaProbeResult, ProviderQuotaTarget, QuotaWindow};
use super::{PROBE_TIMEOUT, endpoint_path, sanitize_error_excerpt};

/// Internal `OpenDesign` console/billing API origin.
const DEFAULT_BILLING_ORIGIN: &str = "https://amr-api.open-design.ai";

/// Session cookie name expected by `OpenDesign`'s internal billing API.
const SESSION_COOKIE_NAME: &str = "__Secure-better-auth.session_token";

/// Workspace discovery endpoint path.
const CURRENT_WORKSPACE_PATH: &str = "/api/v1/workspaces/current";

/// Five-hour rolling Coding Plan window duration in seconds.
const WINDOW_5H_SECONDS: i64 = 18_000;

/// Seven-day Coding Plan window duration in seconds.
const WINDOW_7D_SECONDS: i64 = 604_800;

pub(in crate::quota) async fn probe_opendesign(
    http: &Client,
    target: &ProviderQuotaTarget,
    now_ms: i64,
) -> ProviderQuotaProbeResult {
    let Some(token) = target
        .management_key
        .as_deref()
        .and_then(normalize_session_token)
    else {
        return ProviderQuotaProbeResult {
            provider_id: target.provider_id.clone(),
            status: "partial".to_owned(),
            fetched_at_ms: now_ms,
            windows: Vec::new(),
            balances: Vec::new(),
            rate_limit_rule: None,
            key_label: None,
            spend_summary: None,
            warnings: vec![
                "OpenDesign session cookie (__Secure-better-auth.session_token) is required to query Coding Plan quota."
                    .to_owned(),
            ],
            error: None,
        };
    };

    let origin = billing_origin(target.base_url.as_deref());
    let workspace_url = format!("{origin}{CURRENT_WORKSPACE_PATH}");
    let workspace = match get_cookie_json(http, &workspace_url, &token, None).await {
        Ok(json) => json,
        Err(err) => {
            return ProviderQuotaProbeResult::error_result(&target.provider_id, now_ms, err);
        }
    };

    let Some(workspace_id) = workspace
        .get("workspaceId")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|id| !id.is_empty())
    else {
        return ProviderQuotaProbeResult::error_result(
            &target.provider_id,
            now_ms,
            "OpenDesign workspace response missing workspaceId",
        );
    };

    let usage_url = match coding_plan_usage_url(&origin, workspace_id) {
        Ok(url) => url,
        Err(err) => {
            return ProviderQuotaProbeResult::error_result(&target.provider_id, now_ms, err);
        }
    };
    let body = match get_cookie_json(http, &usage_url, &token, Some(workspace_id)).await {
        Ok(json) => json,
        Err(err) => {
            return ProviderQuotaProbeResult::error_result(&target.provider_id, now_ms, err);
        }
    };

    build_probe_result(&target.provider_id, now_ms, &workspace, &body)
}

fn build_probe_result(
    provider_id: &str,
    now_ms: i64,
    workspace: &Value,
    body: &Value,
) -> ProviderQuotaProbeResult {
    let workspace_name = workspace
        .get("workspaceName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let tier = body
        .get("tier")
        .and_then(Value::as_str)
        .or_else(|| {
            workspace
                .get("personalMembershipTier")
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let key_label = match (workspace_name, tier) {
        (Some(name), Some(tier)) => Some(format!("{name} ({tier})")),
        (Some(name), None) => Some(name.to_owned()),
        (None, Some(tier)) => Some(format!("Tier: {tier}")),
        (None, None) => None,
    };
    let rate_limit_rule = tier.and_then(concurrency_rule_for_tier).map(str::to_owned);

    let mut windows = Vec::new();
    if let Some(items) = body.get("windows").and_then(Value::as_array) {
        for (idx, item) in items.iter().enumerate() {
            if let Some(window) = parse_coding_plan_window(idx, item) {
                windows.push(window);
            }
        }
    }

    let eligible = body.get("eligible").and_then(Value::as_bool);
    let mut warnings = Vec::new();
    if windows.is_empty() {
        if eligible == Some(false) {
            warnings.push(
                "OpenDesign workspace is not eligible for Coding Plan usage windows.".to_owned(),
            );
        } else {
            warnings.push(
                "OpenDesign Coding Plan usage response contained no usable windows.".to_owned(),
            );
        }
    } else if windows.iter().any(|w| w.limited == Some(true)) {
        warnings.push(
            "Coding Plan quota exhausted — OpenDesign may fall back to bonus credits or API wallet balance."
                .to_owned(),
        );
    }

    ProviderQuotaProbeResult {
        provider_id: provider_id.to_owned(),
        status: if warnings.is_empty() { "ok" } else { "partial" }.to_owned(),
        fetched_at_ms: now_ms,
        windows,
        balances: Vec::new(),
        rate_limit_rule,
        key_label,
        spend_summary: None,
        warnings,
        error: None,
    }
}

fn parse_coding_plan_window(idx: usize, item: &Value) -> Option<QuotaWindow> {
    let duration = item.get("durationSeconds").and_then(Value::as_i64);
    let (id, label) = match duration {
        Some(WINDOW_5H_SECONDS) => ("rolling_5h".to_owned(), "5-Hour Coding Plan".to_owned()),
        Some(WINDOW_7D_SECONDS) => ("weekly_7d".to_owned(), "7-Day Coding Plan".to_owned()),
        Some(secs) if secs > 0 && secs % 3600 == 0 => (
            format!("window_{secs}s"),
            format!("{}-Hour Coding Plan", secs / 3600),
        ),
        Some(secs) if secs > 0 => (format!("window_{secs}s"), format!("{secs}s Coding Plan")),
        _ => (format!("window_{idx}"), "Coding Plan Window".to_owned()),
    };

    let used = json_f64(item.get("usedCredits"));
    let limit = json_f64(item.get("limitCredits"));
    let remaining = json_f64(item.get("remainingCredits")).or_else(|| match (limit, used) {
        (Some(l), Some(u)) => Some((l - u).max(0.0)),
        _ => None,
    });
    if used.is_none() && limit.is_none() && remaining.is_none() {
        return None;
    }

    let (used_percent, remaining_percent) = match (used, remaining, limit) {
        (Some(u), _, Some(l)) if l > 0.0 => {
            let (up, rp) = percent_pair(u, l);
            (Some(up), Some(rp))
        }
        (None, Some(r), Some(l)) if l > 0.0 => {
            let (up, rp) = percent_pair((l - r).max(0.0), l);
            (Some(up), Some(rp))
        }
        _ => (None, None),
    };
    let limited = remaining
        .map(|r| r <= 0.0)
        .or_else(|| remaining_percent.map(|rp| rp <= 0.0));
    let reset_at_ms = item
        .get("resetsAt")
        .and_then(Value::as_str)
        .and_then(parse_rfc3339_ms);

    Some(QuotaWindow {
        id,
        label,
        unit: "credits".to_owned(),
        limit,
        used,
        remaining,
        used_percent,
        remaining_percent,
        limited,
        reset_at_ms,
        reset_label: None,
    })
}

fn concurrency_rule_for_tier(tier: &str) -> Option<&'static str> {
    match tier.to_ascii_lowercase().as_str() {
        "go" => Some("10 concurrent slots"),
        "go_plus" | "go-plus" => Some("20 concurrent slots"),
        _ => None,
    }
}

/// Normalize a user-supplied session token, accepting either a bare token value
/// or a pasted `Cookie: __Secure-better-auth.session_token=<TOKEN>` string.
fn normalize_session_token(raw: &str) -> Option<String> {
    let mut text = raw.trim();
    if let Some((prefix, rest)) = text.split_once(':')
        && prefix.trim().eq_ignore_ascii_case("cookie")
    {
        text = rest.trim();
    }
    let needle = format!("{SESSION_COOKIE_NAME}=");
    if let Some(pos) = text.find(&needle) {
        text = &text[pos + needle.len()..];
    }
    let value = text.split(';').next().unwrap_or_default().trim();
    if value.is_empty() || value.contains(['\r', '\n']) {
        return None;
    }
    Some(value.to_owned())
}

/// Resolve the internal billing API origin. Production `OpenDesign` URLs
/// (`amr-link.open-design.ai`, `open-design.ai`, etc.) always target
/// `amr-api.open-design.ai`; custom hosts (local tests/proxies) reduce to origin.
fn billing_origin(base_url: Option<&str>) -> String {
    let Some(raw) = base_url.map(str::trim).filter(|s| !s.is_empty()) else {
        return DEFAULT_BILLING_ORIGIN.to_owned();
    };
    if let Ok(parsed) = Url::parse(raw)
        && let Some(host) = parsed.host_str()
    {
        let lower = host.to_ascii_lowercase();
        if lower == "open-design.ai" || lower.ends_with(".open-design.ai") {
            return DEFAULT_BILLING_ORIGIN.to_owned();
        }
    }
    origin_from_url(raw).unwrap_or_else(|| DEFAULT_BILLING_ORIGIN.to_owned())
}

fn coding_plan_usage_url(origin: &str, workspace_id: &str) -> Result<String, String> {
    let mut url =
        Url::parse(origin).map_err(|err| format!("invalid OpenDesign billing origin: {err}"))?;
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|()| "OpenDesign billing origin cannot be a base URL".to_owned())?;
        segments.clear();
        segments.extend([
            "api",
            "v1",
            "workspaces",
            workspace_id,
            "billing",
            "coding-plan-usage",
        ]);
    }
    Ok(url.into())
}

async fn get_cookie_json(
    http: &Client,
    url: &str,
    session_token: &str,
    workspace_id: Option<&str>,
) -> Result<Value, String> {
    let cookie_header = HeaderValue::from_str(&format!("{SESSION_COOKIE_NAME}={session_token}"))
        .map_err(|_| "OpenDesign session token is not a valid HTTP header value".to_owned())?;
    let mut req = http
        .get(url)
        .header(COOKIE, cookie_header)
        .header(
            USER_AGENT,
            concat!("escape-agent/", env!("CARGO_PKG_VERSION")),
        )
        .header(ACCEPT, "application/json")
        .timeout(PROBE_TIMEOUT);
    if let Some(ws_id) = workspace_id {
        let header_name = HeaderName::from_static("x-vela-workspace-id");
        let header_val = HeaderValue::from_str(ws_id)
            .map_err(|_| "OpenDesign workspaceId is not a valid HTTP header value".to_owned())?;
        req = req.header(header_name, header_val);
    }
    let response = req.send().await.map_err(|err| {
        format!(
            "request failed: {}",
            crate::error::redact_urls(&err.to_string())
        )
    })?;
    let status = response.status();
    let endpoint = endpoint_path(url);
    let text = crate::client::read_text_limited(
        response,
        crate::client::MAX_JSON_RESPONSE_BYTES,
        &endpoint,
    )
    .await
    .map_err(|err| {
        format!(
            "failed to read response body: {}",
            crate::error::redact_urls(&err.to_string())
        )
    })?;
    if !status.is_success() {
        let scrubbed = if session_token.is_empty() {
            text
        } else {
            text.replace(session_token, "[redacted]")
        };
        let excerpt = sanitize_error_excerpt(&scrubbed);
        return Err(if excerpt.is_empty() {
            format!("HTTP {} at {endpoint}", status.as_u16())
        } else {
            format!("HTTP {} at {endpoint}: {excerpt}", status.as_u16())
        });
    }
    serde_json::from_str(&text).map_err(|err| format!("invalid JSON: {err}"))
}

#[cfg(test)]
mod tests {
    use super::{billing_origin, coding_plan_usage_url, normalize_session_token};

    #[test]
    fn normalizes_bare_and_prefixed_session_cookies() {
        assert_eq!(
            normalize_session_token("  tok_abc.123  ").as_deref(),
            Some("tok_abc.123")
        );
        assert_eq!(
            normalize_session_token("Cookie: __Secure-better-auth.session_token=tok_abc; Path=/")
                .as_deref(),
            Some("tok_abc")
        );
        assert_eq!(normalize_session_token("   "), None);
        assert_eq!(
            normalize_session_token("__Secure-better-auth.session_token=; Path=/"),
            None
        );
    }

    #[test]
    fn maps_opendesign_inference_host_to_billing_origin_and_keeps_custom_origin() {
        assert_eq!(
            billing_origin(Some("https://amr-link.open-design.ai/v1")),
            "https://amr-api.open-design.ai"
        );
        assert_eq!(
            billing_origin(Some("https://amr-api.open-design.ai")),
            "https://amr-api.open-design.ai"
        );
        assert_eq!(
            billing_origin(Some("http://127.0.0.1:4123/v1")),
            "http://127.0.0.1:4123"
        );
        assert_eq!(billing_origin(None), "https://amr-api.open-design.ai");
    }

    #[test]
    fn encodes_workspace_id_in_coding_plan_url() {
        assert_eq!(
            coding_plan_usage_url("https://amr-api.open-design.ai", "ws 1/a").unwrap(),
            "https://amr-api.open-design.ai/api/v1/workspaces/ws%201%2Fa/billing/coding-plan-usage"
        );
    }
}
