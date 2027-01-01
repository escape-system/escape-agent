use std::time::Duration;

use crate::error::LlmError;

/// Retry configuration. Durations are short in tests.
#[derive(Debug, Clone)]
pub struct RetryPolicy {
    pub max_attempts: u32,
    pub base: Duration,
    pub max: Duration,
    pub jitter: bool,
    pub max_retry_after: Duration,
    pub max_timeout_retries: u32,
}

impl Default for RetryPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 10,
            base: Duration::from_secs(2),
            max: Duration::from_secs(10),
            jitter: true,
            // One minute is long enough to honor every hint a live provider
            // sends (the observed 429s ask for 1-28 s) while keeping a single
            // `stream()` call from blocking for a quarter hour. `Timeouts::total`
            // is unset by default, so this is the only bound on the wait.
            max_retry_after: Duration::from_secs(60),
            max_timeout_retries: 3,
        }
    }
}

impl RetryPolicy {
    /// A single-attempt policy (`max_attempts: 1`, `max_timeout_retries: 0`)
    /// used when an outer runtime owns retries and key rotation so retry counts
    /// never multiply across layers (`docs/30-tos-safe-harness.md`).
    #[must_use]
    pub fn single_attempt() -> Self {
        Self {
            max_attempts: 1,
            max_timeout_retries: 0,
            ..Self::default()
        }
    }

    /// A deterministic policy used by tests.
    #[must_use]
    pub fn fixed(base: Duration, max: Duration, max_attempts: u32) -> Self {
        Self {
            max_attempts,
            base,
            max,
            jitter: false,
            ..Self::default()
        }
    }

    /// Delay before retry number `attempt` (1 = the first retry).
    ///
    /// `retry_after` is the provider's own instruction. It is a floor: the
    /// returned delay is never shorter than the hint (or than
    /// `max_retry_after` when the hint exceeds it), and jitter is applied only
    /// to our own exponential backoff, so spreading retries can never make us
    /// hammer a provider that asked us to wait.
    #[must_use]
    pub fn delay(&self, attempt: u32, retry_after: Option<Duration>) -> Duration {
        let exponent = attempt.saturating_sub(1).min(20);
        let factor = 1u32.checked_shl(exponent).unwrap_or(u32::MAX);
        let base = self.base.saturating_mul(factor).min(self.max);
        let backoff = if self.jitter {
            // ±25% keeps the exponential shape while spreading retries.
            let roll = random_unit_f64();
            let scale = 0.75 + roll * 0.5;
            base.mul_f64(scale)
        } else {
            base
        };
        let Some(hint) = retry_after else {
            return backoff;
        };
        // Clamp the hint before comparing so an absurd value can neither park
        // the turn nor overflow the arithmetic below, and add positive jitter on
        // top of server hints when jitter is enabled.
        let hint = hint.min(self.max_retry_after);
        let hinted = if self.jitter && hint > Duration::ZERO {
            let max_extra = (hint / 10).min(Duration::from_millis(500));
            let roll = random_unit_f64();
            hint.saturating_add(max_extra.mul_f64(roll))
        } else {
            hint
        };
        backoff.max(hinted).min(self.max.max(self.max_retry_after))
    }
}

#[allow(clippy::cast_precision_loss)]
fn random_unit_f64() -> f64 {
    use ring::rand::SecureRandom;
    const SCALE: f64 = 1.0 / ((1u64 << 53) as f64);
    let mut bytes = [0u8; 8];
    ring::rand::SystemRandom::new()
        .fill(&mut bytes)
        .expect("OS CSPRNG unavailable");
    ((u64::from_le_bytes(bytes) >> 11) as f64) * SCALE
}

/// Mutable attempt state for one call.
#[derive(Debug, Clone)]
pub struct RetryState {
    pub policy: RetryPolicy,
    pub attempt: u32,
    pub timeouts: u32,
}

impl RetryState {
    #[must_use]
    pub fn new(policy: RetryPolicy) -> Self {
        Self {
            policy,
            attempt: 0,
            timeouts: 0,
        }
    }

    /// Record a failed attempt and return the delay, or `None` when exhausted.
    pub fn next_delay(&mut self, error: &LlmError) -> Option<Duration> {
        if !error.is_retryable() && !matches!(error, LlmError::Timeout { .. }) {
            return None;
        }
        if self.attempt + 1 >= self.policy.max_attempts {
            return None;
        }
        if matches!(error, LlmError::Timeout { .. }) {
            self.timeouts += 1;
            if self.timeouts > self.policy.max_timeout_retries {
                return None;
            }
        }
        self.attempt += 1;
        let retry_after = error.retry_after_ms().map(Duration::from_millis);
        Some(self.policy.delay(self.attempt, retry_after))
    }
}

/// Parse a `retry-after` header value.
///
/// Supports both forms RFC 9110 defines: `delta-seconds` (`28`) and an
/// HTTP-date (`Sun, 06 Nov 1994 08:49:37 GMT`). Fractional seconds are
/// tolerated because test servers use them to keep suites fast; a real
/// provider never sends them.
///
/// Unparsable, negative, non-finite, and out-of-range values return `None` so
/// the caller falls back to exponential backoff. This never panics: an
/// overflowing delta (`1e300`) is rejected by [`Duration::try_from_secs_f64`]
/// rather than handed to the panicking `Duration::from_secs_f64`.
#[must_use]
pub fn parse_retry_after(value: &str) -> Option<Duration> {
    let value = value.trim();
    if let Ok(seconds) = value.parse::<f64>() {
        if !seconds.is_finite() || seconds < 0.0 {
            return None;
        }
        // `from_secs_f64` panics when the value exceeds `Duration`'s range;
        // the fallible constructor reports the same input as `None`.
        return Duration::try_from_secs_f64(seconds).ok();
    }
    parse_http_date(value).map(|deadline| {
        // A date far in the future is a valid IMF-fixdate but an absurd wait;
        // the policy caps it, and the wrap to zero cannot happen because the
        // subtraction saturates at 0 for past dates.
        Duration::from_secs(u64::try_from(deadline).unwrap_or(u64::MAX))
    })
}

/// Parse OpenRouter-style `error.metadata.retry_after_seconds` from a JSON error body.
///
/// Accepts finite, non-negative numbers or numeric strings. Overflowing,
/// negative, non-finite, or malformed values return `None`.
#[must_use]
pub fn parse_openrouter_retry_after_ms(body: &str) -> Option<u64> {
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let raw = value.pointer("/error/metadata/retry_after_seconds")?;
    let seconds = if let Some(num) = raw.as_f64() {
        num
    } else {
        raw.as_str()?.trim().parse::<f64>().ok()?
    };
    if !seconds.is_finite() || seconds < 0.0 {
        return None;
    }
    let duration = Duration::try_from_secs_f64(seconds).ok()?;
    u64::try_from(duration.as_millis()).ok()
}

/// Seconds between `value` and the epoch, or `0` for a date in the past.
///
/// Supports all three HTTP-date grammars from RFC 9110 §5.6.7:
/// - IMF-fixdate: `Sun, 06 Nov 1994 08:49:37 GMT`
/// - RFC 850 (obsolete): `Sunday, 06-Nov-94 08:49:37 GMT`
/// - ANSI C `asctime()`: `Sun Nov  6 08:49:37 1994`
///
/// A past date means "retry immediately", so it yields zero rather than a
/// negative duration.
fn parse_http_date(value: &str) -> Option<i64> {
    let parts: Vec<&str> = value.split_whitespace().collect();
    let (year, month, day, time_str) = match parts.as_slice() {
        // IMF-fixdate: Sun, 06 Nov 1994 08:49:37 GMT
        [_weekday, day_s, month_s, year_s, time_s, tz] if tz.eq_ignore_ascii_case("GMT") => (
            year_s.parse::<i64>().ok()?,
            parse_month(month_s)?,
            day_s.parse::<i64>().ok()?,
            *time_s,
        ),
        // RFC 850: Sunday, 06-Nov-94 08:49:37 GMT
        [_weekday, date_s, time_s, tz] if tz.eq_ignore_ascii_case("GMT") => {
            let mut segs = date_s.split('-');
            let day = segs.next()?.parse::<i64>().ok()?;
            let month = parse_month(segs.next()?)?;
            let short_year = segs.next()?.parse::<i64>().ok()?;
            if segs.next().is_some() || !(0..=99).contains(&short_year) {
                return None;
            }
            (expand_rfc850_year(short_year)?, month, day, *time_s)
        }
        // ANSI C asctime(): Sun Nov  6 08:49:37 1994
        [_weekday, month_s, day_s, time_s, year_s] => (
            year_s.parse::<i64>().ok()?,
            parse_month(month_s)?,
            day_s.parse::<i64>().ok()?,
            *time_s,
        ),
        _ => return None,
    };
    let mut time = time_str.split(':');
    let hour = time.next()?.parse::<i64>().ok()?;
    let minute = time.next()?.parse::<i64>().ok()?;
    let second = time.next()?.parse::<i64>().ok()?;
    if time.next().is_some() {
        return None;
    }
    if year < 1970
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return None;
    }
    let seconds =
        days_from_civil(year, month, day) * 86_400 + hour * 3_600 + minute * 60 + second.min(59);
    let now = current_epoch_secs()?;
    // A past date means "retry immediately". `saturating_sub` would clamp to
    // `i64::MIN`, which then wraps to `u64::MAX` in the caller, so compare
    // explicitly instead of relying on saturation.
    Some(if seconds > now { seconds - now } else { 0 })
}

fn parse_month(name: &str) -> Option<i64> {
    match name {
        "Jan" => Some(1),
        "Feb" => Some(2),
        "Mar" => Some(3),
        "Apr" => Some(4),
        "May" => Some(5),
        "Jun" => Some(6),
        "Jul" => Some(7),
        "Aug" => Some(8),
        "Sep" => Some(9),
        "Oct" => Some(10),
        "Nov" => Some(11),
        "Dec" => Some(12),
        _ => None,
    }
}

fn current_epoch_secs() -> Option<i64> {
    Some(
        i64::try_from(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .ok()?
                .as_secs(),
        )
        .unwrap_or(i64::MAX),
    )
}

/// RFC 9110 §5.6.7 two-digit year pivot: if the candidate appears > 50 years
/// in the future relative to the current year, interpret it in the prior century.
fn expand_rfc850_year(short_year: i64) -> Option<i64> {
    let now_days = current_epoch_secs()?.div_euclid(86_400);
    let current_year = civil_year_from_days(now_days);
    let century = (current_year / 100) * 100;
    let mut candidate = century + short_year;
    if candidate > current_year + 50 {
        candidate -= 100;
    } else if candidate < current_year - 50 {
        candidate += 100;
    }
    Some(candidate)
}

fn is_leap_year(year: i64) -> bool {
    (year % 4 == 0 && year % 100 != 0) || year % 400 == 0
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn civil_year_from_days(days_since_epoch: i64) -> i64 {
    let z = days_since_epoch + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    if m <= 2 { y + 1 } else { y }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let year_of_era = year - era * 400;
    let month_prime = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_prime + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
