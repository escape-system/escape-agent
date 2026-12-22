use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::StreamExt;
use reqwest::Response;
use reqwest::header::{ACCEPT, ACCEPT_ENCODING, CONTENT_TYPE, HeaderMap, HeaderName, HeaderValue};

use super::LlmClient;
use crate::catalog::{Protocol, ResolvedModel};
use crate::error::{LlmError, parse_google_error_details, redact_urls};
use crate::event::{LlmRequest, Timeouts};
use crate::quota::{extract_rate_limit, now_epoch_ms};
use crate::retry::{RetryState, parse_openrouter_retry_after_ms, parse_retry_after};
use crate::vertex::is_vertex_target;

/// Maximum catalog response body size accepted from live catalog/discovery fetches (32 MiB).
pub(crate) const MAX_CATALOG_RESPONSE_BYTES: usize = 32 * 1024 * 1024;
/// Maximum JSON provider response or error body size buffered in memory (16 MiB).
pub(crate) const MAX_JSON_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
/// Maximum characters retained from `request-id` / `x-request-id` response headers.
pub(crate) const MAX_REQUEST_ID_CHARS: usize = 128;

#[derive(Clone, Copy)]
pub(super) struct SendTarget<'a> {
    pub(super) provider_id: &'a str,
    pub(super) model_id: &'a str,
    pub(super) cred_slot: &'a str,
    pub(super) est_tokens: u32,
    pub(super) est_cost_usd: f64,
    pub(super) credential_id: Option<&'a str>,
    pub(super) body_bytes: usize,
    pub(super) media_parts: usize,
    pub(super) media_b64_bytes: usize,
}

#[derive(Clone, Copy)]
struct AttemptMeta<'a> {
    provider_id: &'a str,
    model_id: &'a str,
    credential_id: Option<&'a str>,
    body_bytes: usize,
    media_parts: usize,
    media_b64_bytes: usize,
}

fn is_reserved_framing_header(name: &str) -> bool {
    name.eq_ignore_ascii_case("content-type")
        || name.eq_ignore_ascii_case("content-length")
        || name.eq_ignore_ascii_case("content-encoding")
        || name.eq_ignore_ascii_case("accept-encoding")
}

pub(crate) fn url_host(url: &str) -> Option<&str> {
    let after_scheme = url.split_once("://").map_or(url, |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or(after_scheme);
    let host_port = authority
        .rsplit_once('@')
        .map_or(authority, |(_, rest)| rest);
    if host_port.is_empty() {
        return None;
    }
    if let Some(rest) = host_port.strip_prefix('[') {
        return rest.split_once(']').map(|(ipv6, _)| ipv6);
    }
    host_port.split(':').next().filter(|host| !host.is_empty())
}

fn is_opencode_route(provider_id: &str, base_url: &str) -> bool {
    if matches!(provider_id, "opencode" | "opencode-go") {
        return true;
    }
    url_host(base_url).is_some_and(|host| {
        let lower = host.to_ascii_lowercase();
        lower == "opencode.ai" || lower.ends_with(".opencode.ai")
    })
}

fn apply_session_affinity_headers(
    headers: &mut BTreeMap<String, String>,
    cache_key: &str,
    model: &ResolvedModel,
    is_fireworks: bool,
) {
    if is_opencode_route(&model.provider.id, &model.base_url) {
        headers.insert("x-session-affinity".to_string(), cache_key.to_owned());
        headers.insert("x-opencode-session-id".to_string(), cache_key.to_owned());
        headers.insert("x-opencode-session".to_string(), cache_key.to_owned());
        return;
    }
    let Some(sanitized) = crate::fireworks::sanitize_header_value(cache_key) else {
        return;
    };
    let settings = model.settings();
    let is_fireworks_gateway = settings
        .get("fireworksGateway")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    let send_affinity = settings
        .get("sendSessionAffinityHeaders")
        .and_then(serde_json::Value::as_bool)
        == Some(true);
    if is_fireworks || is_fireworks_gateway {
        headers.insert("x-fireworks-session-id".to_string(), sanitized.clone());
        headers.insert("x-session-affinity".to_string(), sanitized);
    } else if send_affinity {
        headers.insert("x-session-affinity".to_string(), sanitized);
    }
}

impl LlmClient {
    pub(super) async fn resolve_headers(
        &self,
        request: &LlmRequest,
        model: &ResolvedModel,
    ) -> Result<Vec<(String, String)>, LlmError> {
        let mut headers = BTreeMap::new();
        let is_vertex = is_vertex_target(&model.provider.id, &model.base_url);
        let is_fireworks =
            crate::fireworks::is_fireworks_route(&model.provider.id, &model.base_url);
        let model_headers = model.headers();
        let has_fireworks_api_key_header = model_headers
            .keys()
            .chain(request.options.headers.keys())
            .any(|name| name.eq_ignore_ascii_case("x-fireworks-api-key"));
        let key = request
            .options
            .api_key
            .clone()
            .or_else(|| model.api_key_from_env());

        if is_vertex {
            let settings = model.settings();
            let token = self
                .adc
                .bearer_token(&self.http, key.as_deref(), &settings)
                .await?;
            headers.insert(
                "Authorization".to_string(),
                format!("Bearer {}", token.as_str()),
            );
        } else {
            match model.protocol {
                Protocol::OpenAiChat | Protocol::OpenAiResponses => {
                    if let Some(key) = &key
                        && !(is_fireworks && has_fireworks_api_key_header)
                    {
                        headers.insert("Authorization".to_string(), format!("Bearer {key}"));
                    }
                }
                Protocol::AnthropicMessages => {
                    if let Some(key) = &key {
                        if is_fireworks {
                            if !has_fireworks_api_key_header {
                                headers
                                    .insert("Authorization".to_string(), format!("Bearer {key}"));
                            }
                        } else {
                            headers.insert("x-api-key".to_string(), key.clone());
                        }
                    }
                    headers.insert("anthropic-version".to_string(), "2023-06-01".to_string());
                }
                Protocol::Gemini | Protocol::GeminiInteractions => {
                    if let Some(key) = &key {
                        headers.insert("x-goog-api-key".to_string(), key.clone());
                    }
                }
                Protocol::Unsupported => {}
            }
        }
        for (name, value) in model_headers {
            if is_reserved_framing_header(&name) {
                tracing::warn!(
                    header = %name,
                    provider = %model.provider.id,
                    model = %model.model.id,
                    "ignoring custom model header that would overwrite a reserved framing header"
                );
                continue;
            }
            headers.insert(name, value);
        }
        if let Some(cache_key) = &request.options.cache_key
            && !cache_key.is_empty()
        {
            apply_session_affinity_headers(&mut headers, cache_key, model, is_fireworks);
        }
        for (name, value) in &request.options.headers {
            if is_reserved_framing_header(name) {
                tracing::warn!(
                    header = %name,
                    provider = %model.provider.id,
                    model = %model.model.id,
                    "ignoring custom request header that would overwrite a reserved framing header"
                );
                continue;
            }
            headers.insert(name.clone(), value.clone());
        }
        Ok(headers.into_iter().collect())
    }

    pub(super) async fn send(
        &self,
        url: &str,
        body: Bytes,
        headers: &[(String, String)],
        timeouts: &Timeouts,
        deadline: Option<Instant>,
        target: Option<SendTarget<'_>>,
    ) -> Result<Response, LlmError> {
        let parsed_headers = parse_headers(headers)?;
        let mut state = RetryState::new(self.retry.clone());
        let prefer_http1 = should_prefer_http1(url);
        let mut retried_body_read_h1 = false;
        loop {
            let permit = if let Some(target) = target {
                Some(
                    self.rate_limiter
                        .acquire(
                            target.provider_id,
                            target.cred_slot,
                            target.est_tokens,
                            target.est_cost_usd,
                        )
                        .await,
                )
            } else {
                None
            };
            let result = self
                .attempt(
                    url,
                    body.clone(),
                    &parsed_headers,
                    timeouts.header,
                    deadline,
                    prefer_http1 || retried_body_read_h1,
                    target.map(|t| AttemptMeta {
                        provider_id: t.provider_id,
                        model_id: t.model_id,
                        credential_id: t.credential_id,
                        body_bytes: t.body_bytes,
                        media_parts: t.media_parts,
                        media_b64_bytes: t.media_b64_bytes,
                    }),
                )
                .await;
            // Release concurrency permit immediately before checking/sleeping on retry
            // so backoff never pins a scarce worker/rate slot.
            drop(permit);
            let error = match result {
                Ok(response) => return Ok(response),
                Err(error) => error,
            };
            if !retried_body_read_h1 && is_body_read_error(&error, body.len()) {
                retried_body_read_h1 = true;
                tracing::warn!(
                    provider = target.map_or("", |t| t.provider_id),
                    model = target.map_or("", |t| t.model_id),
                    body_bytes = body.len(),
                    media_parts = target.map_or(0, |t| t.media_parts),
                    prefer_http1,
                    error = %error,
                    "provider failed with body-read/transport error; retrying once over fresh HTTP/1.1 connection"
                );
                continue;
            }
            let Some(delay) = state.next_delay(&error) else {
                return Err(enrich_body_read_error(error, body.len(), target));
            };
            if let Some(deadline) = deadline {
                let wake = Instant::now() + delay;
                if wake >= deadline {
                    return Err(LlmError::Timeout {
                        phase: "retrying the provider",
                    });
                }
                tokio::time::sleep_until(tokio::time::Instant::from_std(wake)).await;
            } else {
                tokio::time::sleep(delay).await;
            }
        }
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "internal single-call HTTP attempt helper"
    )]
    async fn attempt(
        &self,
        url: &str,
        body: Bytes,
        headers: &[(HeaderName, HeaderValue)],
        header_timeout: Duration,
        deadline: Option<Instant>,
        use_http1: bool,
        target: Option<AttemptMeta<'_>>,
    ) -> Result<Response, LlmError> {
        let client = if use_http1 { &self.http1 } else { &self.http };
        let mut builder = client
            .post(url)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "text/event-stream")
            .header(ACCEPT_ENCODING, "identity")
            .body(body);
        for (name, value) in headers {
            if is_reserved_framing_header(name.as_str()) {
                tracing::warn!(
                    header = %name,
                    "ignoring custom header that would overwrite a reserved framing header"
                );
                continue;
            }
            builder = builder.header(name.clone(), value.clone());
        }

        let header_deadline = Instant::now() + header_timeout;
        let limit = deadline.map_or(header_deadline, |deadline| deadline.min(header_deadline));
        let response =
            match tokio::time::timeout_at(tokio::time::Instant::from_std(limit), builder.send())
                .await
            {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => return Err(error.into()),
                Err(_) => {
                    return Err(LlmError::Timeout {
                        phase: "waiting for response headers",
                    });
                }
            };

        let status = response.status();
        if let Some(meta) = target
            && let Some(snapshot) = extract_rate_limit(
                meta.provider_id,
                meta.model_id,
                status.as_u16(),
                response.headers(),
                now_epoch_ms(),
            )
        {
            self.record_rate_limit(
                snapshot.with_credential_id(meta.credential_id.map(str::to_owned)),
            );
        }
        if status.is_success() {
            return Ok(response);
        }
        let host = url_host(url).unwrap_or("");
        let request_id = extract_request_id(response.headers());
        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        tracing::warn!(
            provider = target.map_or("", |meta| meta.provider_id),
            model = target.map_or("", |meta| meta.model_id),
            host = %host,
            http_version = ?response.version(),
            status = status.as_u16(),
            request_id = request_id.as_deref().unwrap_or(""),
            body_bytes = target.map_or(0, |meta| meta.body_bytes),
            media_parts = target.map_or(0, |meta| meta.media_parts),
            media_b64_bytes = target.map_or(0, |meta| meta.media_b64_bytes),
            content_type = %content_type,
            "provider returned non-2xx HTTP status"
        );
        Err(classify_http_error(response).await)
    }
}

fn parse_headers(headers: &[(String, String)]) -> Result<Vec<(HeaderName, HeaderValue)>, LlmError> {
    headers
        .iter()
        .map(|(name, value)| {
            let parsed_name = HeaderName::from_bytes(name.as_bytes()).map_err(|error| {
                LlmError::InvalidRequest {
                    message: format!("invalid header name `{name}`: {error}"),
                }
            })?;
            let parsed_value =
                HeaderValue::from_str(value).map_err(|error| LlmError::InvalidRequest {
                    message: format!("invalid value for header `{name}`: {error}"),
                })?;
            Ok((parsed_name, parsed_value))
        })
        .collect()
}

async fn classify_http_error(response: Response) -> LlmError {
    let status = response.status();
    let header_retry_after = response
        .headers()
        .get("retry-after-ms")
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| raw.trim().parse::<u64>().ok())
        .or_else(|| {
            response
                .headers()
                .get("retry-after")
                .and_then(|value| value.to_str().ok())
                .and_then(parse_retry_after)
                .map(|delay| u64::try_from(delay.as_millis()).unwrap_or(u64::MAX))
        });
    let should_retry = response
        .headers()
        .get("x-should-retry")
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let body = tokio::time::timeout(
        Duration::from_secs(10),
        read_text_prefix(response, MAX_JSON_RESPONSE_BYTES),
    )
    .await
    .unwrap_or_default();
    let details = parse_google_error_details(&body);
    let openrouter_retry_after = parse_openrouter_retry_after_ms(&body);
    let retry_after = [
        header_retry_after,
        details.retry_after_ms,
        openrouter_retry_after,
    ]
    .into_iter()
    .flatten()
    .max();
    let body = truncate(&redact_urls(&body), 2_000);
    if details.terminal_quota {
        let reason = if details.violations.is_empty() {
            body.clone()
        } else {
            format!("{} ({})", details.violations.join("; "), body)
        };
        return LlmError::QuotaTerminal { message: reason };
    }
    if status.as_u16() == 402 {
        let message = if body.is_empty() {
            "HTTP 402 Payment Required (account balance exhausted)".to_owned()
        } else {
            format!("HTTP 402: {body}")
        };
        return LlmError::QuotaTerminal { message };
    }
    if (body.contains("PROHIBITED_CONTENT") || body.contains("SAFETY")) && status.as_u16() == 400 {
        return LlmError::PolicyBlocked {
            message: format!("HTTP {status}: {body}"),
        };
    }
    if should_retry.as_deref() == Some("false") && status.is_server_error() {
        return LlmError::InvalidRequest {
            message: format!("provider returned HTTP {status}: {body}"),
        };
    }
    LlmError::Http {
        status: status.as_u16(),
        message: if body.is_empty() {
            status
                .canonical_reason()
                .unwrap_or("provider error")
                .to_string()
        } else {
            body
        },
        retry_after_ms: retry_after,
    }
}

pub(crate) fn format_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut out = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let msg = cause.to_string();
        if !msg.is_empty() && !out.contains(&msg) {
            out.push_str(": ");
            out.push_str(&msg);
        }
        source = cause.source();
    }
    redact_urls(&out)
}

/// Extract `x-request-id` or `request-id`, removing control characters and
/// capping length at [`MAX_REQUEST_ID_CHARS`].
pub(crate) fn extract_request_id(headers: &HeaderMap) -> Option<String> {
    ["x-request-id", "request-id"].iter().find_map(|name| {
        let raw = headers.get(*name)?.to_str().ok()?.trim();
        if raw.is_empty() {
            return None;
        }
        let cleaned: String = raw
            .chars()
            .filter(|ch| !ch.is_control())
            .take(MAX_REQUEST_ID_CHARS)
            .collect();
        (!cleaned.is_empty()).then_some(cleaned)
    })
}

/// Stream a response body up to `max_bytes` UTF-8 bytes, failing with
/// [`LlmError::InvalidRequest`] if the server exceeds the limit.
pub(crate) async fn read_text_limited(
    response: Response,
    max_bytes: usize,
    label: &str,
) -> Result<String, LlmError> {
    let safe_label = redact_urls(label);
    if let Some(len) = response.content_length()
        && len > u64::try_from(max_bytes).unwrap_or(u64::MAX)
    {
        return Err(LlmError::InvalidRequest {
            message: format!(
                "response body from {safe_label} exceeds {max_bytes} byte limit (content-length: {len})"
            ),
        });
    }
    let mut buf = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| LlmError::from(error.without_url()))?;
        if buf.len().saturating_add(chunk.len()) > max_bytes {
            return Err(LlmError::InvalidRequest {
                message: format!("response body from {safe_label} exceeds {max_bytes} byte limit"),
            });
        }
        buf.extend_from_slice(&chunk);
    }
    String::from_utf8(buf).map_err(|error| LlmError::Catalog {
        message: format!("response body from {safe_label} is not valid UTF-8: {error}"),
    })
}

/// Stream at most `max_bytes` of an error response body and decode lossily.
pub(crate) async fn read_text_prefix(response: Response, max_bytes: usize) -> String {
    let mut buf = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            break;
        };
        let remaining = max_bytes.saturating_sub(buf.len());
        if remaining == 0 {
            break;
        }
        let take = chunk.len().min(remaining);
        buf.extend_from_slice(&chunk[..take]);
        if take < chunk.len() || buf.len() >= max_bytes {
            break;
        }
    }
    String::from_utf8_lossy(&buf).into_owned()
}

pub(super) fn join_url(base: &str, path: &str) -> String {
    let base = base.trim_end_matches('/');
    if path.starts_with('/') {
        format!("{base}{path}")
    } else {
        format!("{base}/{path}")
    }
}

pub(super) fn should_prefer_http1(url: &str) -> bool {
    url_host(url).is_some_and(|host| {
        let lower = host.to_ascii_lowercase();
        lower == "api.malibu.tech" || lower.ends_with(".malibu.tech")
    })
}

fn is_body_read_error(error: &LlmError, body_bytes: usize) -> bool {
    // Only retry reasonably sized JSON bodies over a fresh HTTP/1.1 connection;
    // truly oversized bodies (> 16 MiB) are rejected deterministically by gateways.
    if body_bytes > 16 * 1024 * 1024 {
        return false;
    }
    matches!(
        error,
        LlmError::Http { status: 400 | 408 | 422, message, .. }
            if message.to_ascii_lowercase().contains("could not read request body")
    ) || matches!(error, LlmError::Transport { .. })
}

fn enrich_body_read_error(
    error: LlmError,
    body_bytes: usize,
    target: Option<SendTarget<'_>>,
) -> LlmError {
    match error {
        LlmError::Http {
            status,
            message,
            retry_after_ms,
        } if status == 413
            || (matches!(status, 400 | 408 | 422) && {
                let lower = message.to_ascii_lowercase();
                lower.contains("could not read request body")
                    || lower.contains("request body too large")
                    || lower.contains("payload too large")
            }) =>
        {
            let media_parts = target.map_or(0, |t| t.media_parts);
            let mib_x100 = body_bytes.saturating_mul(100) / (1024 * 1024);
            let whole = mib_x100 / 100;
            let frac = mib_x100 % 100;
            LlmError::Http {
                status,
                message: format!(
                    "{message} (request body: {whole}.{frac:02} MiB, media parts: {media_parts})"
                ),
                retry_after_ms,
            }
        }
        other => other,
    }
}

fn truncate(value: &str, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value.to_string();
    }
    value.chars().take(limit).collect()
}
