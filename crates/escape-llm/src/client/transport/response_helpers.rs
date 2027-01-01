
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
