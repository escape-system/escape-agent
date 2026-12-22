//! Fireworks AI / Nexus routing helpers, response metadata parsing, and Signals API client.
//!
//! Keeps host checks strict (preventing affinity/credential leaks to spoofed URLs),
//! validates header lengths and control characters, and rejects invalid Signals API
//! payloads locally before issuing an HTTP request. Provider API keys never appear
//! in errors or log lines.

use std::time::Duration;

use reqwest::Client;
use reqwest::header::{AUTHORIZATION, CONTENT_TYPE, HeaderMap};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use crate::client::url_host;
use crate::error::LlmError;

/// Canonical catalog provider ID for Fireworks AI.
pub const FIREWORKS_PROVIDER_ID: &str = "fireworks-ai";
/// Fireworks Nexus Auto router model ID.
pub const FIREWORKS_AUTO_MODEL_ID: &str = "auto";
/// Standard Fireworks control/API base URL.
pub const FIREWORKS_API_BASE: &str = "https://api.fireworks.ai";
/// US-region Fireworks control/API base URL.
pub const FIREWORKS_US_API_BASE: &str = "https://us.api.fireworks.ai";
/// Standard Fireworks OpenAI-compatible inference base URL.
pub const FIREWORKS_INFERENCE_BASE: &str = "https://api.fireworks.ai/inference/v1";
/// US-region Fireworks OpenAI-compatible inference base URL.
pub const FIREWORKS_US_INFERENCE_BASE: &str = "https://us.api.fireworks.ai/inference/v1";
/// Maximum number of signals accepted in one atomic `signals:batch` request.
pub const MAX_SIGNALS_BATCH: usize = 100;

const MAX_HEADER_VALUE_LEN: usize = 256;
const CONTROL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// Routed response metadata captured from Fireworks / `FireRouter` headers or body.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FireworksRoutingMeta {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub served_model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
}

impl FireworksRoutingMeta {
    /// Returns `true` when neither field was captured.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.served_model.is_none() && self.trace_id.is_none()
    }
}

/// Returns `true` when the request targets Fireworks AI (by provider ID or host).
///
/// Host matching is strict (`fireworks.ai` or `*.fireworks.ai`), so lookalike
/// hosts (`evilfireworks.ai`, `fireworks.ai.evil.example`, or userinfo spoofs)
/// never match.
#[must_use]
pub fn is_fireworks_route(provider_id: &str, base_url: &str) -> bool {
    if provider_id.eq_ignore_ascii_case("fireworks-ai")
        || provider_id.eq_ignore_ascii_case("fireworks")
    {
        return true;
    }
    url_host(base_url).is_some_and(|host| {
        let lower = host.to_ascii_lowercase();
        lower == "fireworks.ai" || lower.ends_with(".fireworks.ai")
    })
}

/// Rewrite `https://api.fireworks.ai/...` to `https://us.api.fireworks.ai/...`
/// when `settings.region` is `"us"` (case-insensitive). Custom/gateway URLs and
/// already-regional URLs are returned unchanged.
#[must_use]
pub fn resolve_fireworks_base_url(base_url: &str, settings: &Map<String, Value>) -> String {
    let wants_us = settings
        .get("region")
        .and_then(Value::as_str)
        .is_some_and(|region| region.trim().eq_ignore_ascii_case("us"));
    if !wants_us {
        return base_url.to_owned();
    }
    let Some((scheme, rest)) = base_url.split_once("://") else {
        return base_url.to_owned();
    };
    let split = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..split];
    let suffix = &rest[split..];
    if let Some((userinfo, host_port)) = authority.rsplit_once('@') {
        let (host, port) = split_host_port(host_port);
        if host.eq_ignore_ascii_case("api.fireworks.ai") {
            return format!("{scheme}://{userinfo}@us.api.fireworks.ai{port}{suffix}");
        }
        return base_url.to_owned();
    }
    let (host, port) = split_host_port(authority);
    if host.eq_ignore_ascii_case("api.fireworks.ai") {
        format!("{scheme}://us.api.fireworks.ai{port}{suffix}")
    } else {
        base_url.to_owned()
    }
}

fn split_host_port(host_port: &str) -> (&str, &str) {
    if host_port.starts_with('[') {
        if let Some(end) = host_port.find(']') {
            return (&host_port[..=end], &host_port[end + 1..]);
        }
        return (host_port, "");
    }
    match host_port.split_once(':') {
        Some((host, port)) => (host, &host_port[host.len()..host.len() + 1 + port.len()]),
        None => (host_port, ""),
    }
}

/// Derive the Fireworks control/API origin (stripping `/inference/v1`,
/// `/inference`, or `/v1`) while preserving custom test origins.
#[must_use]
pub fn fireworks_control_base_url(base_url: &str) -> String {
    let trimmed = base_url.trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return FIREWORKS_API_BASE.to_owned();
    }
    for suffix in ["/inference/v1", "/inference", "/v1"] {
        if let Some(stripped) = trimmed.strip_suffix(suffix) {
            return stripped.trim_end_matches('/').to_owned();
        }
    }
    trimmed.to_owned()
}

/// Return a trimmed header value when it is non-empty, at most 256 bytes, and
/// free of control characters (matching Fireworks session/end-user header rules).
#[must_use]
pub fn sanitize_header_value(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > MAX_HEADER_VALUE_LEN
        || trimmed.chars().any(char::is_control)
    {
        return None;
    }
    Some(trimmed.to_owned())
}

/// Extract `FireRouter` served model and trace ID from response headers.
///
/// Prefers direct Fireworks headers (`x-firerouter-served-model`,
/// `x-firerouter-trace-id`) and falls back to `LiteLLM`'s `llm_provider-`
/// forwarded variants.
#[must_use]
pub fn extract_routing_meta(headers: &HeaderMap) -> Option<FireworksRoutingMeta> {
    let served_model = header_first(
        headers,
        &[
            "x-firerouter-served-model",
            "llm_provider-x-firerouter-served-model",
        ],
    );
    let trace_id = header_first(
        headers,
        &[
            "x-firerouter-trace-id",
            "llm_provider-x-firerouter-trace-id",
        ],
    );
    let meta = FireworksRoutingMeta {
        served_model,
        trace_id,
    };
    (!meta.is_empty()).then_some(meta)
}

fn header_first(headers: &HeaderMap, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        headers
            .get(*name)
            .and_then(|value| value.to_str().ok())
            .and_then(sanitize_header_value)
    })
}

/// Strip an optional leading `accounts/` prefix from a Fireworks account ID.
#[must_use]
pub fn strip_accounts_prefix(account_id: &str) -> &str {
    let trimmed = account_id.trim();
    trimmed.strip_prefix("accounts/").unwrap_or(trimmed).trim()
}

/// Typed scalar value accepted by the Fireworks Signals API.
///
/// Fireworks rejects text values; only boolean, integer, and finite floating-point
/// values are valid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub enum SignalValue {
    #[serde(rename = "bool_value")]
    Bool(bool),
    #[serde(rename = "int_value")]
    Int(i64),
    #[serde(rename = "double_value")]
    Double(f64),
}

impl SignalValue {
    /// Validate that floating-point values are finite.
    pub fn validate(&self) -> Result<(), LlmError> {
        if let Self::Double(value) = self
            && !value.is_finite()
        {
            return Err(LlmError::InvalidRequest {
                message: "signal double_value must be a finite number".to_owned(),
            });
        }
        Ok(())
    }
}

/// One feedback signal submitted to `POST /v1/accounts/{account_id}/signals:batch`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub struct FireworksSignal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trace_id: Option<String>,
    pub external_event_id: String,
    pub signal_name: String,
    pub value: SignalValue,
}

impl FireworksSignal {
    /// Validate required fields, target linkage (`session_id` or `trace_id`),
    /// control-character safety, and finite numeric value.
    pub fn validate(&self) -> Result<(), LlmError> {
        let session = self
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        let trace = self
            .trace_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if session.is_none() && trace.is_none() {
            return Err(LlmError::InvalidRequest {
                message: "signal requires either `session_id` or `trace_id`".to_owned(),
            });
        }
        if session.is_some_and(|s| s.chars().any(char::is_control)) {
            return Err(LlmError::InvalidRequest {
                message: "signal `session_id` must not contain control characters".to_owned(),
            });
        }
        if trace.is_some_and(|s| s.chars().any(char::is_control)) {
            return Err(LlmError::InvalidRequest {
                message: "signal `trace_id` must not contain control characters".to_owned(),
            });
        }
        let event_id = self.external_event_id.trim();
        if event_id.is_empty() || event_id.chars().any(char::is_control) {
            return Err(LlmError::InvalidRequest {
                message: "signal `external_event_id` must be non-empty without control characters"
                    .to_owned(),
            });
        }
        let name = self.signal_name.trim();
        if name.is_empty() || name.chars().any(char::is_control) {
            return Err(LlmError::InvalidRequest {
                message: "signal `signal_name` must be non-empty without control characters"
                    .to_owned(),
            });
        }
        self.value.validate()
    }
}

/// Resolve the Fireworks account ID via `GET {api_base}/verifyApiKey`.
///
/// Reads the `x-fireworks-account-id` response header and strips any leading
/// `accounts/` prefix. Never logs or returns `api_key`.
pub async fn verify_account_id(
    http: &Client,
    api_base: &str,
    api_key: &str,
) -> Result<String, LlmError> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(LlmError::InvalidRequest {
            message: "Fireworks API key is empty".to_owned(),
        });
    }
    let origin = fireworks_control_base_url(api_base);
    let url = format!("{origin}/verifyApiKey");
    let response = http
        .get(&url)
        .timeout(CONTROL_REQUEST_TIMEOUT)
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .send()
        .await
        .map_err(|error| LlmError::Transport {
            message: crate::client::format_error_chain(&error),
        })?;
    let status = response.status();
    if !status.is_success() {
        let body = read_truncated_body(response).await;
        return Err(LlmError::Http {
            status: status.as_u16(),
            message: if body.is_empty() {
                status
                    .canonical_reason()
                    .unwrap_or("Fireworks verifyApiKey failed")
                    .to_owned()
            } else {
                body
            },
            retry_after_ms: None,
        });
    }
    let raw_account = response
        .headers()
        .get("x-fireworks-account-id")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| LlmError::Provider {
            message: "Fireworks /verifyApiKey response omitted x-fireworks-account-id header"
                .to_owned(),
        })?;
    let account_id = strip_accounts_prefix(raw_account);
    if account_id.is_empty() || account_id.contains('/') || account_id.chars().any(char::is_control)
    {
        return Err(LlmError::Provider {
            message: "Fireworks /verifyApiKey returned an invalid x-fireworks-account-id header"
                .to_owned(),
        });
    }
    Ok(account_id.to_owned())
}

/// Submit 1..=100 atomic feedback signals to
/// `POST {api_base}/v1/accounts/{account_id}/signals:batch`.
///
/// Never logs or includes `api_key` in errors. Upstream HTTP statuses (such as
/// `403` for custom-role service accounts or `404` for wrong accounts) are
/// returned verbatim via [`LlmError::Http`].
pub async fn send_signals(
    http: &Client,
    api_base: &str,
    api_key: &str,
    account_id: &str,
    signals: &[FireworksSignal],
) -> Result<(), LlmError> {
    let key = api_key.trim();
    if key.is_empty() {
        return Err(LlmError::InvalidRequest {
            message: "Fireworks API key is empty".to_owned(),
        });
    }
    let account = strip_accounts_prefix(account_id);
    if account.is_empty() || account.contains('/') || account.chars().any(char::is_control) {
        return Err(LlmError::InvalidRequest {
            message: "Fireworks account_id must be a single non-empty identifier".to_owned(),
        });
    }
    if signals.is_empty() {
        return Err(LlmError::InvalidRequest {
            message: "at least one signal is required".to_owned(),
        });
    }
    if signals.len() > MAX_SIGNALS_BATCH {
        return Err(LlmError::InvalidRequest {
            message: format!(
                "Fireworks signals:batch accepts at most {MAX_SIGNALS_BATCH} signals per request (got {})",
                signals.len()
            ),
        });
    }
    for signal in signals {
        signal.validate()?;
    }
    let origin = fireworks_control_base_url(api_base);
    let url = format!("{origin}/v1/accounts/{account}/signals:batch");
    let body = serde_json::to_vec(&json!({ "signals": signals })).map_err(|error| {
        LlmError::InvalidRequest {
            message: format!("could not encode Fireworks signals batch: {error}"),
        }
    })?;
    let response = http
        .post(&url)
        .timeout(CONTROL_REQUEST_TIMEOUT)
        .header(AUTHORIZATION, format!("Bearer {key}"))
        .header(CONTENT_TYPE, "application/json")
        .body(body)
        .send()
        .await
        .map_err(|error| LlmError::Transport {
            message: crate::client::format_error_chain(&error),
        })?;
    let status = response.status();
    if status.is_success() {
        return Ok(());
    }
    let body = read_truncated_body(response).await;
    Err(LlmError::Http {
        status: status.as_u16(),
        message: if body.is_empty() {
            status
                .canonical_reason()
                .unwrap_or("Fireworks signals:batch failed")
                .to_owned()
        } else {
            body
        },
        retry_after_ms: None,
    })
}

async fn read_truncated_body(response: reqwest::Response) -> String {
    let body = tokio::time::timeout(
        Duration::from_secs(10),
        crate::client::read_text_prefix(response, crate::client::MAX_JSON_RESPONSE_BYTES),
    )
    .await
    .unwrap_or_default();
    let redacted = crate::error::redact_urls(&body);
    if redacted.chars().count() <= 2_000 {
        redacted
    } else {
        redacted.chars().take(2_000).collect()
    }
}
