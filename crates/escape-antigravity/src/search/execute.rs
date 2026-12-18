//! Cloud Code Assist grounded search request execution and account rotation.

use super::parse::parse_grounding_response;
use super::types::GoogleSearchOutput;
use crate::accounts::ModelFamily;
use crate::constants::{
    HeaderStyle, SEARCH_MODEL, SEARCH_SYSTEM_INSTRUCTION, SEARCH_THINKING_BUDGET_DEEP,
    SEARCH_THINKING_BUDGET_FAST, SEARCH_TIMEOUT_MS, headers_for_style,
};
use crate::error::{AntigravityError, Result};
use crate::rotation::{extract_retry_info_from_body, parse_rate_limit_reason};
use crate::service::AntigravityService;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::fmt::Write as _;
use std::time::Duration;

pub(crate) fn validate_search_urls(urls: &[String]) -> Result<Vec<String>> {
    let mut clean = Vec::with_capacity(urls.len());
    for raw in urls {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.contains(['\r', '\n']) {
            return Err(AntigravityError::Config(
                "google_search URL must not be empty or contain newlines".to_owned(),
            ));
        }
        let parsed = url::Url::parse(trimmed).map_err(|err| {
            AntigravityError::Config(format!("invalid google_search URL '{trimmed}': {err}"))
        })?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err(AntigravityError::Config(format!(
                "unsupported google_search URL scheme '{}'; only http and https are allowed",
                parsed.scheme()
            )));
        }
        clean.push(parsed.to_string());
    }
    Ok(clean)
}

/// Execute a Cloud Code Assist `/v1internal:generateContent` grounded search request.
pub async fn execute_google_search(
    service: &AntigravityService,
    query: &str,
    urls: &[String],
    deep_thinking: Option<bool>,
) -> Result<GoogleSearchOutput> {
    let validated_urls = validate_search_urls(urls)?;
    let cfg = service.config();
    let deep = deep_thinking.unwrap_or(matches!(
        cfg.web_search.default_mode,
        crate::config::SearchMode::Deep
    ));
    let thinking_budget = if deep {
        SEARCH_THINKING_BUDGET_DEEP
    } else {
        SEARCH_THINKING_BUDGET_FAST
    };

    let mut prompt = query.trim().to_owned();
    if !validated_urls.is_empty() {
        prompt.push_str("\n\nURLs to inspect:\n");
        for u in &validated_urls {
            let _ = writeln!(prompt, "- {u}");
        }
    }

    let mut tools = vec![json!({ "googleSearch": {} })];
    if !validated_urls.is_empty() {
        tools.push(json!({ "urlContext": {} }));
    }

    let hub_version = service.version().current();
    let url = format!(
        "{}/v1internal:generateContent",
        service.endpoints().antigravity_endpoint
    );
    let headers = headers_for_style(HeaderStyle::Antigravity, &hub_version);

    let max_accounts = service.account_count().max(1);
    let mut tried_hashes = HashSet::new();
    let mut last_err: Option<AntigravityError> = None;

    for _ in 0..max_accounts {
        let selected = match service.select_account_for_request_excluding_hashes(
            ModelFamily::Gemini,
            HeaderStyle::Antigravity,
            SEARCH_MODEL,
            &tried_hashes,
            None,
        ) {
            Ok(Some(picked)) => picked,
            Ok(None) => break,
            Err(err) => {
                last_err = Some(err);
                break;
            }
        };
        let account_hash = selected.account.token_hash.clone();
        tried_hashes.insert(account_hash.clone());

        match execute_search_with_account(
            service,
            &account_hash,
            &url,
            &headers,
            &prompt,
            &tools,
            thinking_budget,
        )
        .await
        {
            Ok(Some(out)) => return Ok(out),
            Ok(None) => {}
            Err(err) => last_err = Some(err),
        }
    }

    Err(last_err.unwrap_or_else(|| {
        AntigravityError::NoAccounts("no usable Antigravity account for google_search".to_owned())
    }))
}

fn build_search_payload(
    project_id: &str,
    prompt: &str,
    tools: &[Value],
    thinking_budget: u32,
) -> Value {
    json!({
        "project": project_id,
        "model": SEARCH_MODEL,
        "request": {
            "contents": [{
                "role": "user",
                "parts": [{ "text": prompt }]
            }],
            "systemInstruction": {
                "role": "user",
                "parts": [{ "text": SEARCH_SYSTEM_INSTRUCTION }]
            },
            "tools": tools,
            "generationConfig": {
                "thinkingConfig": {
                    "thinkingBudget": thinking_budget,
                    "includeThoughts": false
                }
            }
        },
        "requestType": "agent",
        "userAgent": "antigravity"
    })
}

async fn execute_search_with_account(
    service: &AntigravityService,
    account_hash: &str,
    url: &str,
    headers: &crate::constants::HeaderSet,
    prompt: &str,
    tools: &[Value],
    thinking_budget: u32,
) -> Result<Option<GoogleSearchOutput>> {
    let mut creds = match service
        .credentials_for_account_by_hash(account_hash, false)
        .await
    {
        Ok(c) => c,
        Err(err) => {
            service.refund_token_by_hash(account_hash);
            return Err(err);
        }
    };

    let mut refreshed_on_401 = false;
    loop {
        let payload = build_search_payload(&creds.project_id, prompt, tools, thinking_budget);
        let mut req = service
            .http_client()
            .post(url)
            .timeout(Duration::from_millis(SEARCH_TIMEOUT_MS))
            .bearer_auth(&creds.access_token)
            .header("Content-Type", "application/json")
            .json(&payload);
        for (k, v) in headers.to_pairs() {
            req = req.header(k, v);
        }

        let resp = match req.send().await {
            Ok(r) => r,
            Err(err) => {
                service.refund_token_by_hash(account_hash);
                let _ = service.mark_failure_by_hash(account_hash);
                return Err(err.into());
            }
        };
        let status = resp.status().as_u16();
        if resp.status().is_success() {
            let body_json: Value = match resp.json().await {
                Ok(v) => v,
                Err(err) => {
                    service.refund_token_by_hash(account_hash);
                    return Err(err.into());
                }
            };
            service.mark_success_by_hash(account_hash);
            return Ok(Some(parse_grounding_response(&body_json)));
        }

        if status == 401 && !refreshed_on_401 {
            refreshed_on_401 = true;
            match service
                .credentials_for_account_by_hash(account_hash, true)
                .await
            {
                Ok(new_creds) => {
                    creds = new_creds;
                    continue;
                }
                Err(err) => {
                    service.refund_token_by_hash(account_hash);
                    return Err(err);
                }
            }
        }

        let retry_hdr = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let retry_ms_hdr = resp
            .headers()
            .get("retry-after-ms")
            .and_then(|v| v.to_str().ok())
            .map(str::to_owned);
        let body = resp.text().await.unwrap_or_default();
        service.refund_token_by_hash(account_hash);

        if status == 429 || matches!(status, 503 | 529) {
            let reason = parse_rate_limit_reason(status, &body);
            let retry_delay_ms =
                extract_retry_info_from_body(&body, retry_hdr.as_deref(), retry_ms_hdr.as_deref());
            service.mark_rate_limited_by_hash(
                account_hash,
                ModelFamily::Gemini,
                HeaderStyle::Antigravity,
                Some(SEARCH_MODEL),
                reason,
                retry_delay_ms,
            );
            return Err(AntigravityError::Upstream { status, body });
        }
        return Err(AntigravityError::Upstream { status, body });
    }
}
