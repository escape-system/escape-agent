//! Rate-limit reason classification, retry backoff calculation, Health Score tracking,
//! Token Bucket throttling, and hybrid multi-account scoring.

mod trackers;

#[cfg(test)]
mod tests;

pub use trackers::{
    HealthScoreTracker, HybridCandidate, TokenBucketTracker, select_hybrid_account,
};

use serde::{Deserialize, Serialize};

/// Normalized reason why a Cloud Code Assist attempt failed or hit a limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RateLimitReason {
    /// Upstream `QUOTA_EXHAUSTED` (quota window depleted, longer cooldown).
    QuotaExhausted,
    /// Short-burst `RATE_LIMIT_EXCEEDED` / RPM ceiling.
    RateLimitExceeded,
    /// `MODEL_CAPACITY_EXHAUSTED` (short transient saturation).
    ModelCapacityExhausted,
    /// Upstream 5xx server overload.
    ServerError,
    /// Unclassified 429 or transient error.
    Unknown,
}

impl RateLimitReason {
    /// Base minimum backoff in milliseconds when upstream omits a retry hint.
    #[must_use]
    pub const fn min_delay_ms(self) -> i64 {
        match self {
            Self::QuotaExhausted => 60_000,
            Self::RateLimitExceeded | Self::Unknown => 30_000,
            Self::ModelCapacityExhausted => 15_000,
            Self::ServerError => 10_000,
        }
    }
}

/// Classify a Cloud Code Assist error status + response body into [`RateLimitReason`].
#[must_use]
pub fn parse_rate_limit_reason(status: u16, body: &str) -> RateLimitReason {
    if status >= 500 {
        tracing::debug!(
            status,
            reason = "server_error",
            "antigravity: rate-limit reason classified"
        );
        return RateLimitReason::ServerError;
    }
    let upper = body.to_ascii_uppercase();
    // Quota-family reasons win over the generic rate-limit arm: a 429 whose body says
    // `Resource has been exhausted (e.g. check quota)` is a depleted quota window, which
    // needs the longer cooldown on that quota key rather than a short burst ceiling.
    // `MODEL_CAPACITY_EXHAUSTED` is treated the same way so transient saturation backs off cleanly.
    if upper.contains("RESOURCE_EXHAUSTED")
        || upper.contains("RESOURCE EXHAUSTED")
        || upper.contains("RESOURCE HAS BEEN EXHAUSTED")
        || upper.contains("QUOTA_EXHAUSTED")
        || upper.contains("QUOTA EXHAUSTED")
        || upper.contains("INSUFFICIENT_QUOTA")
        || upper.contains("MODEL_CAPACITY_EXHAUSTED")
        || upper.contains("DAILY LIMIT")
        || upper.contains("CHECK QUOTA")
    {
        return RateLimitReason::QuotaExhausted;
    }
    if upper.contains("CAPACITY_EXHAUSTED") || upper.contains("OVERLOADED") {
        return RateLimitReason::ModelCapacityExhausted;
    }
    if upper.contains("RATE_LIMIT_EXCEEDED")
        || upper.contains("RATE LIMIT")
        || upper.contains("TOO_MANY_REQUESTS")
        || upper.contains("TOO MANY REQUESTS")
        || status == 429
    {
        return RateLimitReason::RateLimitExceeded;
    }
    tracing::debug!(
        status,
        reason = ?RateLimitReason::Unknown,
        "antigravity: rate-limit reason classified"
    );
    RateLimitReason::Unknown
}

/// Parse Google RPC / natural-language duration strings (`"1h2m3s"`, `"500ms"`, `"2.5s"`)
/// into milliseconds.
#[must_use]
pub fn parse_duration_ms(input: &str) -> Option<i64> {
    let s = input.trim();
    if s.is_empty() || s.starts_with('-') {
        return None;
    }

    // Fast path: plain numeric seconds (e.g. from Retry-After: "30").
    if s.chars().all(|c| c.is_ascii_digit() || c == '.')
        && let Ok(secs) = s.parse::<f64>()
        && secs.is_finite()
        && secs >= 0.0
    {
        return Some(saturating_f64_to_i64(secs * 1000.0));
    }

    let mut total_ms: f64 = 0.0;
    let mut matched_any = false;
    let mut rest = s;

    while !rest.is_empty() {
        rest = rest.trim_start();
        if rest.is_empty() {
            break;
        }
        if rest.starts_with('-') {
            return None;
        }
        let num_end = rest
            .find(|c: char| !(c.is_ascii_digit() || c == '.'))
            .unwrap_or(rest.len());
        if num_end == 0 {
            return None;
        }
        let Ok(num) = rest[..num_end].parse::<f64>() else {
            return None;
        };
        rest = rest[num_end..].trim_start();
        let unit_end = rest
            .find(|c: char| !(c.is_alphabetic() || c == 'µ' || c == 'μ'))
            .unwrap_or(rest.len());
        let unit = rest[..unit_end].to_ascii_lowercase();
        let multiplier = match unit.as_str() {
            "ns" => 1e-6,
            "us" | "µs" | "μs" => 1e-3,
            "ms" | "millisecond" | "milliseconds" => 1.0,
            "s" | "sec" | "secs" | "second" | "seconds" => 1000.0,
            "m" | "min" | "mins" | "minute" | "minutes" => 60_000.0,
            "h" | "hr" | "hrs" | "hour" | "hours" => 3_600_000.0,
            "d" | "day" | "days" => 86_400_000.0,
            _ => return None,
        };
        total_ms += num * multiplier;
        matched_any = true;
        rest = &rest[unit_end..];
    }

    if matched_any && total_ms.is_finite() && total_ms >= 0.0 {
        Some(saturating_f64_to_i64(total_ms))
    } else {
        None
    }
}

/// Extract upstream retry delay (milliseconds) from Google Cloud Code JSON `details`,
/// error messages, or HTTP `Retry-After` / `retry-after-ms` headers.
#[must_use]
pub fn extract_retry_info_from_body(
    body: &str,
    retry_after_header: Option<&str>,
    retry_after_ms_header: Option<&str>,
) -> Option<i64> {
    if let Some(ms_hdr) = retry_after_ms_header
        && let Ok(ms) = ms_hdr.trim().parse::<i64>()
        && ms >= 0
    {
        return Some(ms);
    }

    if let Ok(json) = serde_json::from_str::<serde_json::Value>(body) {
        if let Some(ms) = find_retry_delay_in_json(&json) {
            return Some(ms);
        }
        if let Some(msg) = json
            .pointer("/error/message")
            .and_then(serde_json::Value::as_str)
            && let Some(ms) = extract_duration_from_message(msg)
        {
            return Some(ms);
        }
    }

    if let Some(ms) = extract_duration_from_message(body) {
        return Some(ms);
    }

    if let Some(hdr) = retry_after_header
        && let Some(ms) = parse_duration_ms(hdr)
    {
        return Some(ms);
    }

    None
}

fn find_retry_delay_in_json(val: &serde_json::Value) -> Option<i64> {
    match val {
        serde_json::Value::Object(map) => {
            if let Some(delay) = map.get("retryDelay").and_then(serde_json::Value::as_str)
                && let Some(ms) = parse_duration_ms(delay)
            {
                return Some(ms);
            }
            if let Some(delay) = map
                .get("quotaResetDelay")
                .and_then(serde_json::Value::as_str)
                && let Some(ms) = parse_duration_ms(delay)
            {
                return Some(ms);
            }
            for child in map.values() {
                if let Some(ms) = find_retry_delay_in_json(child) {
                    return Some(ms);
                }
            }
            None
        }
        serde_json::Value::Array(items) => {
            for item in items {
                if let Some(ms) = find_retry_delay_in_json(item) {
                    return Some(ms);
                }
            }
            None
        }
        _ => None,
    }
}

fn extract_duration_from_message(msg: &str) -> Option<i64> {
    let lower = msg.to_ascii_lowercase();
    for marker in [
        "reset after ",
        "try again in ",
        "retry in ",
        "retry after ",
        "wait ",
    ] {
        for (idx, _) in lower.match_indices(marker) {
            let tail = &lower[idx + marker.len()..];
            let token: String = tail
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '.' || *c == ' ')
                .collect();
            let trimmed = token.trim();
            // Stop cleanly before trailing non-duration words.
            let candidate = trimmed
                .split(" before ")
                .next()
                .unwrap_or(trimmed)
                .split(". ")
                .next()
                .unwrap_or(trimmed)
                .trim_end_matches('.');
            if let Some(ms) = parse_duration_ms(candidate) {
                return Some(ms);
            }
        }
    }
    None
}

/// Compute backoff delay in milliseconds honoring upstream hints and capped exponential growth.
#[must_use]
pub fn calculate_backoff_ms(
    reason: RateLimitReason,
    consecutive_failures: u32,
    retry_after_ms: Option<i64>,
    default_retry_ms: i64,
    max_backoff_ms: i64,
) -> i64 {
    let hinted = retry_after_ms.unwrap_or(0).max(0);
    // Respect explicit upstream `Retry-After` hints (even short ones like 2 s)
    // and reason-specific minimums instead of flattening everything to 60 s.
    let base = if hinted > 0 {
        hinted.max(1000)
    } else {
        reason
            .min_delay_ms()
            .max(1000)
            .min(default_retry_ms.max(1000))
    };
    let shift = consecutive_failures.saturating_sub(1).min(10);
    let exp = base.saturating_mul(1_i64 << shift);
    let max_cap = max_backoff_ms.max(base).max(hinted);
    exp.max(hinted).min(max_cap)
}

#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
fn saturating_f64_to_i64(val: f64) -> i64 {
    if val >= i64::MAX as f64 {
        i64::MAX
    } else if val <= 0.0 {
        0
    } else {
        val.round() as i64
    }
}
