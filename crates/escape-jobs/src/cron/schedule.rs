use jiff::Timestamp;
use jiff::civil::{Date, DateTime};
use jiff::tz::{AmbiguousOffset, Offset, TimeZone};

use crate::error::JobError;
use crate::types::JobScheduleSpec;

const MS_PER_SECOND: u128 = 1_000;
const MS_PER_MINUTE: u128 = 60 * MS_PER_SECOND;
const MS_PER_HOUR: u128 = 60 * MS_PER_MINUTE;
const MS_PER_DAY: u128 = 24 * MS_PER_HOUR;
const MS_PER_WEEK: u128 = 7 * MS_PER_DAY;
const CRON_HORIZON_DAYS: i64 = 366 * 12;

/// Resolves an optional timezone name into its canonical validated representation.
///
/// Accepts `"UTC"` / `"Z"` (case-insensitive), fixed offsets (`"+HH:MM"` / `"-HH:MM"`),
/// and real IANA timezone names (e.g. `"Europe/Istanbul"`, `"America/New_York"`).
/// When `tz` is `None` or empty/whitespace, falls back to the system IANA timezone
/// name or `"UTC"`.
pub fn resolve_timezone(tz: Option<&str>) -> Result<String, JobError> {
    let Some(raw) = tz.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(TimeZone::system().iana_name().unwrap_or("UTC").to_owned());
    };
    let (_zone, canonical) = parse_timezone_with_name(raw)?;
    Ok(canonical)
}

/// Parses a positive duration string into milliseconds.
///
/// Supports case-insensitive, whitespace-tolerant single or compound terms such as
/// `"90 seconds"`, `"5 minutes"`, `"2 hours"`, `"1 day"`, `"500 ms"`, `"15s"`,
/// `"2h"`, `"1d"`, `"1w"`, and `"1h 30m"`.
pub fn parse_duration_ms(input: &str) -> Result<u64, JobError> {
    let raw = input.trim();
    if raw.is_empty() {
        return Err(JobError::InvalidSchedule(
            "duration must not be empty".to_owned(),
        ));
    }
    let bytes = raw.as_bytes();
    let mut pos = 0;
    let mut total_ms: u128 = 0;
    let mut parsed_any = false;

    while pos < bytes.len() {
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos >= bytes.len() {
            break;
        }
        let num_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_digit() {
            pos += 1;
        }
        if pos == num_start {
            return Err(JobError::InvalidSchedule(format!(
                "invalid duration `{raw}`"
            )));
        }
        let value: u128 = raw[num_start..pos]
            .parse()
            .map_err(|_| JobError::InvalidSchedule(format!("duration value overflows `{raw}`")))?;
        while pos < bytes.len() && bytes[pos].is_ascii_whitespace() {
            pos += 1;
        }
        let unit_start = pos;
        while pos < bytes.len() && bytes[pos].is_ascii_alphabetic() {
            pos += 1;
        }
        if pos == unit_start {
            return Err(JobError::InvalidSchedule(format!(
                "duration missing unit in `{raw}`"
            )));
        }
        let unit_ms = match raw[unit_start..pos].to_ascii_lowercase().as_str() {
            "ms" | "msec" | "msecs" | "millisecond" | "milliseconds" => 1_u128,
            "s" | "sec" | "secs" | "second" | "seconds" => MS_PER_SECOND,
            "m" | "min" | "mins" | "minute" | "minutes" => MS_PER_MINUTE,
            "h" | "hr" | "hrs" | "hour" | "hours" => MS_PER_HOUR,
            "d" | "day" | "days" => MS_PER_DAY,
            "w" | "wk" | "wks" | "week" | "weeks" => MS_PER_WEEK,
            other => {
                return Err(JobError::InvalidSchedule(format!(
                    "unknown duration unit `{other}` in `{raw}`"
                )));
            }
        };
        let term = value
            .checked_mul(unit_ms)
            .ok_or_else(|| JobError::InvalidSchedule(format!("duration overflows `{raw}`")))?;
        total_ms = total_ms
            .checked_add(term)
            .ok_or_else(|| JobError::InvalidSchedule(format!("duration overflows `{raw}`")))?;
        parsed_any = true;
    }

    if !parsed_any {
        return Err(JobError::InvalidSchedule(format!(
            "invalid duration `{raw}`"
        )));
    }
    let ms = u64::try_from(total_ms)
        .map_err(|_| JobError::InvalidSchedule(format!("duration overflows u64: `{raw}`")))?;
    if ms == 0 {
        return Err(JobError::InvalidSchedule(
            "duration must be positive".to_owned(),
        ));
    }
    Ok(ms)
}

/// Parses an automation timestamp into epoch milliseconds using `tz` for wall-clock inputs.
///
/// Accepts:
/// - relative `"in <duration>"` (resolved against `now_ms`)
/// - integer epoch milliseconds
/// - RFC 3339 / ISO instant with `Z` or numeric offset
/// - wall-clock datetime without offset resolved DST-safely in `tz`
pub fn parse_automation_time_ms(input: &str, tz: &str, now_ms: i64) -> Result<i64, JobError> {
    let zone = parse_timezone(tz)?;
    let raw = input.trim();
    if raw.is_empty() {
        return Err(JobError::InvalidSchedule(
            "automation time must not be empty".to_owned(),
        ));
    }

    if let Some(rest) = strip_in_prefix(raw) {
        let delta_u64 = parse_duration_ms(rest)?;
        let delta = i64::try_from(delta_u64)
            .map_err(|_| JobError::InvalidSchedule(format!("duration overflows i64: `{raw}`")))?;
        return now_ms
            .checked_add(delta)
            .ok_or_else(|| JobError::InvalidSchedule(format!("time overflows i64: `{raw}`")));
    }

    if let Ok(epoch_ms) = raw.parse::<i64>() {
        return Ok(epoch_ms);
    }

    if let Ok(ts) = raw.parse::<Timestamp>() {
        return Ok(ts.as_millisecond());
    }

    if let Ok(dt) = raw.parse::<DateTime>() {
        let zdt = zone
            .to_ambiguous_zoned_datetime(dt)
            .compatible()
            .map_err(|err| {
                JobError::InvalidSchedule(format!(
                    "cannot resolve wall-clock time `{raw}` in timezone `{tz}`: {err}"
                ))
            })?;
        return Ok(zdt.timestamp().as_millisecond());
    }

    Err(JobError::InvalidSchedule(format!(
        "invalid automation time `{raw}`"
    )))
}

/// Validates a 5-field cron expression or a 6-field expression with a single fixed second.
pub fn validate_cron_expr(expr: &str) -> Result<(), JobError> {
    CronExpr::parse(expr).map(|_| ())
}

/// Computes the next cron firing strictly after `after_ms` in timezone `tz`.
///
/// Supports standard 5-field cron (`min hour dom month dow`) and 6-field cron
/// (`sec min hour dom month dow`) only when the seconds field resolves to a single
/// fixed value. On DST spring-forward gaps, non-existent civil times are skipped.
/// On DST fall-back repeated hours, the first (earlier) occurrence is used so the
/// schedule stays strictly monotonic without looping or double-firing.
pub fn next_cron_after_tz(expr: &str, tz: &str, after_ms: i64) -> Result<i64, JobError> {
    let cron = CronExpr::parse(expr)?;
    let zone = parse_timezone(tz)?;
    let start_ts = Timestamp::from_millisecond(after_ms).map_err(|err| {
        JobError::InvalidSchedule(format!("timestamp `{after_ms}` out of range: {err}"))
    })?;
    let start_zdt = start_ts.to_zoned_datetime(zone.clone());
    let mut date: Date = start_zdt.date();
    let start_slot = u16::from(start_zdt.hour().unsigned_abs()) * 60
        + u16::from(start_zdt.minute().unsigned_abs());
    let second = i8::try_from(cron.second).unwrap_or(0);

    for day_offset in 0..=CRON_HORIZON_DAYS {
        let month = u8::try_from(date.month()).unwrap_or(0);
        let day = u8::try_from(date.day()).unwrap_or(0);
        let weekday = u8::try_from(date.weekday().to_sunday_zero_offset()).unwrap_or(0);
        if cron.matches_day(month, day, weekday) {
            for &hour in &cron.hours {
                let hour_i8 = i8::try_from(hour).unwrap_or(0);
                for &minute in &cron.minutes {
                    let slot_in_day = u16::from(hour) * 60 + u16::from(minute);
                    if day_offset == 0 && slot_in_day < start_slot {
                        continue;
                    }
                    let minute_i8 = i8::try_from(minute).unwrap_or(0);
                    let dt = date.at(hour_i8, minute_i8, second, 0);
                    let ambiguous = zone.to_ambiguous_timestamp(dt);
                    let ts = match ambiguous.offset() {
                        AmbiguousOffset::Unambiguous { offset } => offset.to_timestamp(dt).ok(),
                        AmbiguousOffset::Fold { before, .. } => before.to_timestamp(dt).ok(),
                        AmbiguousOffset::Gap { .. } => None,
                    };
                    let Some(ts) = ts else { continue };
                    let candidate_ms = ts.as_millisecond();
                    if candidate_ms > after_ms {
                        return Ok(candidate_ms);
                    }
                }
            }
        }
        date = date.tomorrow().map_err(|err| {
            JobError::InvalidSchedule(format!(
                "cron expression `{expr}` exceeded calendar range: {err}"
            ))
        })?;
    }

    Err(JobError::InvalidSchedule(format!(
        "cron expression `{expr}` does not fire within 12 years"
    )))
}

/// Formats `epoch_ms` as an ISO 8601 timestamp localized in `tz`.
///
/// Falls back to UTC if `tz` cannot be parsed, or to the decimal epoch string if
/// `epoch_ms` is outside `jiff::Timestamp` range.
pub fn format_iso_in_tz(epoch_ms: i64, tz: &str) -> String {
    let Ok(ts) = Timestamp::from_millisecond(epoch_ms) else {
        return epoch_ms.to_string();
    };
    let (zone, is_utc) = match parse_timezone_with_name(tz) {
        Ok((zone, canonical)) => (zone, canonical == "UTC"),
        Err(_) => (TimeZone::UTC, true),
    };
    let zdt = ts.to_zoned_datetime(zone);
    let has_millis = epoch_ms.rem_euclid(1_000) != 0;
    let dt = if has_millis {
        zdt.strftime("%Y-%m-%dT%H:%M:%S%.3f").to_string()
    } else {
        zdt.strftime("%Y-%m-%dT%H:%M:%S").to_string()
    };
    if is_utc && zdt.offset() == Offset::UTC {
        format!("{dt}Z")
    } else {
        format!("{dt}{}", zdt.strftime("%:z"))
    }
}

/// Advances a repeating interval schedule while preserving phase and skipping missed slots.
///
/// When `now_ms >= prev_due_ms`, computes
/// `prev_due_ms + (floor((now_ms - prev_due_ms) / every_ms) + 1) * every_ms`.
/// When `now_ms < prev_due_ms` (e.g. slight backward clock step after firing), returns
/// `prev_due_ms + every_ms` so the next slot still moves forward.
pub fn next_every_due_ms(prev_due_ms: i64, every_ms: i64, now_ms: i64) -> i64 {
    if every_ms <= 0 {
        return prev_due_ms;
    }
    let diff = now_ms.saturating_sub(prev_due_ms);
    if diff < 0 {
        return prev_due_ms.saturating_add(every_ms);
    }
    let steps = diff.div_euclid(every_ms).saturating_add(1);
    prev_due_ms.saturating_add(steps.saturating_mul(every_ms))
}

/// Validates a schedule spec and computes its initial `next_due_ms`.
pub(crate) fn initial_due_ms(spec: &JobScheduleSpec, now_ms: i64) -> Result<i64, JobError> {
    validate_limits(spec)?;
    if let Some(delay) = spec.delay_ms {
        let delta = i64::try_from(delay)
            .map_err(|_| JobError::InvalidSchedule("delayMs overflows i64".to_owned()))?;
        return now_ms
            .checked_add(delta)
            .ok_or_else(|| JobError::InvalidSchedule("delayMs overflows timestamp".to_owned()));
    }
    if let Some(at) = spec.at_ms {
        return Ok(at);
    }
    if let Some(every) = spec.every_ms {
        if every == 0 {
            return Err(JobError::InvalidSchedule(
                "everyMs must be positive".to_owned(),
            ));
        }
        let delta = i64::try_from(every)
            .map_err(|_| JobError::InvalidSchedule("everyMs overflows i64".to_owned()))?;
        return now_ms
            .checked_add(delta)
            .ok_or_else(|| JobError::InvalidSchedule("everyMs overflows timestamp".to_owned()));
    }
    if let Some(expr) = spec.cron.as_deref() {
        let tz = effective_schedule_tz(spec.tz.as_deref());
        return next_cron_after_tz(expr, tz, now_ms);
    }
    Err(JobError::InvalidSchedule(
        "schedule requires one of delayMs, atMs, everyMs, or cron".to_owned(),
    ))
}

/// Computes the next due timestamp after one firing, or `None` for one-shots
/// or exhausted limits (`max_runs`, `ends_at_ms`).
pub(crate) fn next_due_after(
    spec: &JobScheduleSpec,
    now_ms: i64,
    prev_due_ms: i64,
    next_run_count: u32,
) -> Result<Option<i64>, JobError> {
    if let Some(max_runs) = spec.max_runs
        && next_run_count >= max_runs
    {
        return Ok(None);
    }
    let next = if let Some(every) = spec.every_ms {
        let step = i64::try_from(every)
            .map_err(|_| JobError::InvalidSchedule("everyMs overflows i64".to_owned()))?;
        if step <= 0 {
            return Ok(None);
        }
        Some(next_every_due_ms(prev_due_ms, step, now_ms))
    } else if let Some(expr) = spec.cron.as_deref() {
        let tz = effective_schedule_tz(spec.tz.as_deref());
        Some(next_cron_after_tz(expr, tz, now_ms.max(prev_due_ms))?)
    } else {
        None
    };
    if let (Some(slot), Some(ends_at)) = (next, spec.ends_at_ms)
        && slot > ends_at
    {
        return Ok(None);
    }
    Ok(next)
}

fn effective_schedule_tz(tz: Option<&str>) -> &str {
    tz.map(str::trim).filter(|s| !s.is_empty()).unwrap_or("UTC")
}

fn strip_in_prefix(raw: &str) -> Option<&str> {
    let prefix = raw.get(..2)?;
    if !prefix.eq_ignore_ascii_case("in") {
        return None;
    }
    let rest = &raw[2..];
    let first = rest.chars().next()?;
    first.is_whitespace().then(|| rest.trim_start())
}

fn validate_limits(spec: &JobScheduleSpec) -> Result<(), JobError> {
    let trigger_count = usize::from(spec.delay_ms.is_some())
        + usize::from(spec.at_ms.is_some())
        + usize::from(spec.every_ms.is_some())
        + usize::from(spec.cron.is_some());
    if trigger_count == 0 {
        return Err(JobError::InvalidSchedule(
            "schedule requires one of delayMs, atMs, everyMs, or cron".to_owned(),
        ));
    }
    if trigger_count > 1 {
        return Err(JobError::InvalidSchedule(
            "specify only one of delayMs, atMs, everyMs, or cron".to_owned(),
        ));
    }
    if let Some(0) = spec.max_runs {
        return Err(JobError::InvalidSchedule(
            "maxRuns must be at least 1".to_owned(),
        ));
    }
    Ok(())
}

fn parse_timezone(tz: &str) -> Result<TimeZone, JobError> {
    parse_timezone_with_name(tz).map(|(zone, _)| zone)
}

fn parse_timezone_with_name(tz: &str) -> Result<(TimeZone, String), JobError> {
    let raw = tz.trim();
    if raw.is_empty() || raw.eq_ignore_ascii_case("utc") || raw.eq_ignore_ascii_case("z") {
        return Ok((TimeZone::UTC, "UTC".to_owned()));
    }
    if raw.starts_with('+') || raw.starts_with('-') {
        let sign = if raw.starts_with('-') { -1_i32 } else { 1_i32 };
        let rest = &raw[1..];
        let (h, m) = rest
            .split_once(':')
            .ok_or_else(|| JobError::InvalidSchedule(format!("invalid timezone offset `{raw}`")))?;
        if h.is_empty()
            || m.is_empty()
            || !h.bytes().all(|b| b.is_ascii_digit())
            || !m.bytes().all(|b| b.is_ascii_digit())
        {
            return Err(JobError::InvalidSchedule(format!(
                "invalid timezone offset `{raw}`"
            )));
        }
        let hours: i32 = h
            .parse()
            .map_err(|_| JobError::InvalidSchedule(format!("invalid timezone hour `{raw}`")))?;
        let mins: i32 = m
            .parse()
            .map_err(|_| JobError::InvalidSchedule(format!("invalid timezone minute `{raw}`")))?;
        if hours > 23 || mins > 59 {
            return Err(JobError::InvalidSchedule(format!(
                "out-of-range timezone `{raw}`"
            )));
        }
        let total_seconds = sign * (hours * 3_600 + mins * 60);
        let offset = Offset::from_seconds(total_seconds)
            .map_err(|err| JobError::InvalidSchedule(format!("invalid timezone `{raw}`: {err}")))?;
        let sign_char = if sign < 0 { '-' } else { '+' };
        return Ok((
            TimeZone::fixed(offset),
            format!("{sign_char}{hours:02}:{mins:02}"),
        ));
    }
    let zone = TimeZone::get(raw).map_err(|_| {
        JobError::InvalidSchedule(format!(
            "unsupported timezone `{raw}` (use UTC, +HH:MM/-HH:MM, or an IANA zone)"
        ))
    })?;
    let canonical = zone.iana_name().unwrap_or(raw).to_owned();
    Ok((zone, canonical))
}

struct CronExpr {
    second: u8,
    minutes: Vec<u8>,
    hours: Vec<u8>,
    days: Vec<u8>,
    months: Vec<u8>,
    weekdays: Vec<u8>,
    dom_wildcard: bool,
    dow_wildcard: bool,
}
