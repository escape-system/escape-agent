//! IANA timezone & DST-safe scheduling helpers and 5/6-field cron evaluator.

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

impl CronExpr {
    fn parse(expr: &str) -> Result<Self, JobError> {
        let fields: Vec<&str> = expr.split_whitespace().collect();
        let (second, offset) = match fields.len() {
            5 => (0_u8, 0_usize),
            6 => {
                let seconds = parse_field(fields[0], 0, 59, false)?;
                if seconds.len() != 1 {
                    return Err(JobError::InvalidSchedule(format!(
                        "sub-minute cron is not supported; seconds field must be a single fixed value in `{expr}`"
                    )));
                }
                (seconds[0], 1_usize)
            }
            _ => {
                return Err(JobError::InvalidSchedule(format!(
                    "cron must have 5 or 6 fields, got `{expr}`"
                )));
            }
        };
        let minutes = parse_field(fields[offset], 0, 59, false)?;
        let hours = parse_field(fields[offset + 1], 0, 23, false)?;
        let days = parse_field(fields[offset + 2], 1, 31, false)?;
        let months = parse_field(fields[offset + 3], 1, 12, false)?;
        let weekdays = parse_field(fields[offset + 4], 0, 7, true)?;
        Ok(Self {
            second,
            minutes,
            hours,
            days,
            months,
            weekdays,
            dom_wildcard: fields[offset + 2] == "*",
            dow_wildcard: fields[offset + 4] == "*",
        })
    }

    fn matches_day(&self, month: u8, day: u8, weekday: u8) -> bool {
        if !self.months.contains(&month) {
            return false;
        }
        let day_match = self.days.contains(&day);
        let weekday_match = self.weekdays.contains(&weekday);
        match (self.dom_wildcard, self.dow_wildcard) {
            (true, true) => true,
            (true, false) => weekday_match,
            (false, true) => day_match,
            (false, false) => day_match || weekday_match,
        }
    }
}

fn parse_field(field: &str, min: u8, max: u8, allow_seven: bool) -> Result<Vec<u8>, JobError> {
    let mut set = vec![false; usize::from(max) + 1];
    for part in field.split(',') {
        let (range_part, step) = if let Some((left, step_str)) = part.split_once('/') {
            let step: u8 =
                step_str.parse().ok().filter(|&v| v > 0).ok_or_else(|| {
                    JobError::InvalidSchedule(format!("invalid cron step `{part}`"))
                })?;
            (left, step)
        } else {
            (part, 1)
        };
        let (start, end) = if range_part == "*" {
            (min, max)
        } else if let Some((a, b)) = range_part.split_once('-') {
            (parse_cron_num(a, min, max)?, parse_cron_num(b, min, max)?)
        } else {
            let single = parse_cron_num(range_part, min, max)?;
            (single, if step > 1 { max } else { single })
        };
        if start > end {
            return Err(JobError::InvalidSchedule(format!(
                "invalid cron range `{part}`"
            )));
        }
        let mut val = start;
        while val <= end {
            let mapped = if allow_seven && val == 7 { 0 } else { val };
            set[usize::from(mapped)] = true;
            val = val.saturating_add(step);
            if step == 0 || val > end {
                break;
            }
        }
    }
    let out: Vec<u8> = set
        .iter()
        .enumerate()
        .filter_map(|(i, &hit)| hit.then_some(u8::try_from(i).ok()?))
        .collect();
    if out.is_empty() {
        return Err(JobError::InvalidSchedule(format!(
            "empty cron field `{field}`"
        )));
    }
    Ok(out)
}

fn parse_cron_num(text: &str, min: u8, max: u8) -> Result<u8, JobError> {
    let num: u8 = text
        .parse()
        .map_err(|_| JobError::InvalidSchedule(format!("invalid cron token `{text}`")))?;
    if num < min || num > max {
        return Err(JobError::InvalidSchedule(format!(
            "cron value `{num}` out of range {min}..={max}"
        )));
    }
    Ok(num)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ts_ms(iso: &str) -> i64 {
        iso.parse::<Timestamp>()
            .expect("valid test timestamp")
            .as_millisecond()
    }

    #[test]
    fn cron_next_tick_and_timezone_offset() {
        // 2026-01-01T00:00:00Z = 1767225600000 ms
        let now = 1_767_225_600_000_i64;
        let spec = JobScheduleSpec {
            cron: Some("30 2 * * *".to_owned()),
            tz: Some("+02:00".to_owned()),
            ..Default::default()
        };
        let due = initial_due_ms(&spec, now).expect("valid cron");
        // 02:30 at +02:00 = 00:30 UTC
        assert_eq!(due, now + 30 * 60_000);
    }

    #[test]
    fn repeating_every_preserves_phase_and_max_runs() {
        let spec = JobScheduleSpec {
            every_ms: Some(10_000),
            max_runs: Some(2),
            ..Default::default()
        };
        let first = initial_due_ms(&spec, 1_000).expect("first");
        assert_eq!(first, 11_000);
        let second = next_due_after(&spec, 25_000, first, 1).expect("second");
        // Missed slot at 21_000 advances in phase to 31_000.
        assert_eq!(second, Some(31_000));
        let done = next_due_after(&spec, 31_000, 31_000, 2).expect("done");
        assert_eq!(done, None);
    }

    #[test]
    fn resolve_timezone_handles_utc_offsets_iana_and_invalid() {
        assert_eq!(resolve_timezone(Some("utc")).expect("utc"), "UTC");
        assert_eq!(resolve_timezone(Some("Z")).expect("z"), "UTC");
        assert_eq!(resolve_timezone(Some("+02:00")).expect("+02:00"), "+02:00");
        assert_eq!(resolve_timezone(Some("-5:30")).expect("-5:30"), "-05:30");
        assert_eq!(
            resolve_timezone(Some("Europe/Istanbul")).expect("istanbul"),
            "Europe/Istanbul"
        );
        assert_eq!(
            resolve_timezone(Some("America/New_York")).expect("ny"),
            "America/New_York"
        );
        let fallback = resolve_timezone(None).expect("system tz");
        assert!(!fallback.is_empty());
        assert!(resolve_timezone(Some("Mars/Olympus_Mons")).is_err());
        assert!(resolve_timezone(Some("+24:00")).is_err());
        assert!(resolve_timezone(Some("+02:60")).is_err());
        assert!(resolve_timezone(Some("+ab:00")).is_err());
        assert!(resolve_timezone(Some("+-1:00")).is_err());
    }

    #[test]
    fn parse_duration_ms_valid_invalid_zero_and_overflow() {
        assert_eq!(parse_duration_ms("500 ms").expect("ms"), 500);
        assert_eq!(parse_duration_ms("15s").expect("15s"), 15_000);
        assert_eq!(parse_duration_ms("90 seconds").expect("90s"), 90_000);
        assert_eq!(parse_duration_ms("5 MINUTES").expect("5m"), 300_000);
        assert_eq!(parse_duration_ms("2h").expect("2h"), 7_200_000);
        assert_eq!(parse_duration_ms("2 hours").expect("2 hours"), 7_200_000);
        assert_eq!(parse_duration_ms("1 day").expect("1d"), 86_400_000);
        assert_eq!(parse_duration_ms("1d").expect("1d"), 86_400_000);
        assert_eq!(parse_duration_ms("1w").expect("1w"), 604_800_000);
        assert_eq!(parse_duration_ms(" 1h  30m ").expect("compound"), 5_400_000);
        assert_eq!(parse_duration_ms("1h30m").expect("adjacent"), 5_400_000);

        for bad in [
            "",
            "   ",
            "0s",
            "0 ms",
            "-5m",
            "10",
            "abc",
            "5 lightyears",
            "99999999999999999999999999999999999999999d",
            "18446744073709551615s",
        ] {
            assert!(
                parse_duration_ms(bad).is_err(),
                "expected error for `{bad}`"
            );
        }
    }

    #[test]
    fn parse_automation_time_ms_relative_epoch_iso_and_dst_wall_clock() {
        let now = ts_ms("2026-12-20T12:00:00Z");

        assert_eq!(
            parse_automation_time_ms("in 20 minutes", "UTC", now).expect("in 20m"),
            now + 20 * 60_000
        );
        assert_eq!(
            parse_automation_time_ms("IN  1 hour", "America/New_York", now).expect("IN 1h"),
            now + 3_600_000
        );
        assert_eq!(
            parse_automation_time_ms(&now.to_string(), "UTC", 0).expect("epoch ms"),
            now
        );
        assert_eq!(
            parse_automation_time_ms("2026-12-20T15:00:00Z", "UTC", now).expect("rfc3339 Z"),
            ts_ms("2026-12-20T15:00:00Z")
        );
        assert_eq!(
            parse_automation_time_ms("2026-12-20T15:00:00+03:00", "UTC", now)
                .expect("rfc3339 offset"),
            ts_ms("2026-12-20T12:00:00Z")
        );
        // America/New_York winter (EST, UTC-5)
        assert_eq!(
            parse_automation_time_ms("2026-12-20T09:00", "America/New_York", now).expect("ny est"),
            ts_ms("2026-12-20T14:00:00Z")
        );
        assert_eq!(
            parse_automation_time_ms("2026-12-20 09:00:00", "America/New_York", now)
                .expect("ny est space"),
            ts_ms("2026-12-20T14:00:00Z")
        );
        // America/New_York summer (EDT, UTC-4)
        assert_eq!(
            parse_automation_time_ms("2026-07-15T09:00", "America/New_York", now).expect("ny edt"),
            ts_ms("2026-07-15T13:00:00Z")
        );
        // Spring-forward gap (2026-03-08 02:30 does not exist in America/New_York -> 03:30 EDT = 07:30Z)
        assert_eq!(
            parse_automation_time_ms("2026-03-08T02:30", "America/New_York", now)
                .expect("ny spring gap"),
            ts_ms("2026-03-08T07:30:00Z")
        );
        // Fall-back fold (2026-11-01 01:30 occurs twice -> compatible picks earlier EDT = 05:30Z)
        assert_eq!(
            parse_automation_time_ms("2026-11-01T01:30", "America/New_York", now)
                .expect("ny fall fold"),
            ts_ms("2026-11-01T05:30:00Z")
        );

        assert!(parse_automation_time_ms("", "UTC", now).is_err());
        assert!(parse_automation_time_ms("in 0s", "UTC", now).is_err());
        assert!(parse_automation_time_ms("not-a-time", "UTC", now).is_err());
        assert!(parse_automation_time_ms("2026-12-20T09:00", "Invalid/Zone", now).is_err());
    }

    #[test]
    fn next_cron_after_tz_handles_utc_offset_iana_and_dst() {
        // UTC
        assert_eq!(
            next_cron_after_tz("0 9 * * *", "UTC", ts_ms("2026-12-20T08:59:59Z")).expect("utc"),
            ts_ms("2026-12-20T09:00:00Z")
        );
        // Fixed offset +02:00
        assert_eq!(
            next_cron_after_tz("30 2 * * *", "+02:00", ts_ms("2026-01-01T00:00:00Z"))
                .expect("offset"),
            ts_ms("2026-01-01T00:30:00Z")
        );
        // Europe/Istanbul (UTC+3 year-round): 09:00 local = 06:00Z
        assert_eq!(
            next_cron_after_tz(
                "0 9 * * *",
                "Europe/Istanbul",
                ts_ms("2026-12-20T05:59:00Z")
            )
            .expect("istanbul"),
            ts_ms("2026-12-20T06:00:00Z")
        );
        // America/New_York spring-forward (2026-03-08 02:00 EST -> 03:00 EDT):
        // 02:30 does not exist on 2026-03-08, so it skips to 2026-03-09 02:30 EDT (06:30Z).
        assert_eq!(
            next_cron_after_tz(
                "30 2 * * *",
                "America/New_York",
                ts_ms("2026-03-08T06:00:00Z")
            )
            .expect("spring forward skip"),
            ts_ms("2026-03-09T06:30:00Z")
        );
        // Minute-by-minute across spring-forward gap jumps from 01:59 EST (06:59Z) to 03:00 EDT (07:00Z).
        assert_eq!(
            next_cron_after_tz(
                "* * * * *",
                "America/New_York",
                ts_ms("2026-03-08T06:59:00Z")
            )
            .expect("spring forward minute jump"),
            ts_ms("2026-03-08T07:00:00Z")
        );
        // America/New_York fall-back (2026-11-01 01:00..01:59 occurs twice):
        // Before fold: picks first 01:30 EDT (05:30Z).
        let first = next_cron_after_tz(
            "30 1 * * *",
            "America/New_York",
            ts_ms("2026-11-01T04:59:00Z"),
        )
        .expect("fall back first");
        assert_eq!(first, ts_ms("2026-11-01T05:30:00Z"));
        // After firing at first 01:30 EDT: advances strictly forward to 2026-11-02 01:30 EST (06:30Z) without looping.
        let second =
            next_cron_after_tz("30 1 * * *", "America/New_York", first).expect("fall back second");
        assert_eq!(second, ts_ms("2026-11-02T06:30:00Z"));
        // Starting inside the repeated second 01:xx EST hour also advances strictly forward without looping.
        let from_second_hour = next_cron_after_tz(
            "30 1 * * *",
            "America/New_York",
            ts_ms("2026-11-01T06:10:00Z"),
        )
        .expect("from second fall-back hour");
        assert_eq!(from_second_hour, ts_ms("2026-11-02T06:30:00Z"));
    }

    #[test]
    fn cron_six_field_accepts_single_second_and_rejects_sub_minute() {
        validate_cron_expr("0 30 9 * * *").expect("fixed 0s");
        validate_cron_expr("45 30 9 * * *").expect("fixed 45s");
        assert_eq!(
            next_cron_after_tz("45 30 9 * * *", "UTC", ts_ms("2026-12-20T09:30:00Z"))
                .expect("same minute later second"),
            ts_ms("2026-12-20T09:30:45Z")
        );
        assert_eq!(
            next_cron_after_tz("45 30 9 * * *", "UTC", ts_ms("2026-12-20T09:30:45Z"))
                .expect("exact match advances"),
            ts_ms("2026-12-21T09:30:45Z")
        );

        for bad in [
            "* 30 9 * * *",
            "*/15 30 9 * * *",
            "0,30 30 9 * * *",
            "0-10 30 9 * * *",
            "0 0 30 9 * * *",
            "0 9 * *",
        ] {
            assert!(
                validate_cron_expr(bad).is_err(),
                "expected error for `{bad}`"
            );
        }
    }

    #[test]
    fn next_every_due_ms_preserves_phase() {
        assert_eq!(next_every_due_ms(1_000, 10_000, 1_000), 11_000);
        assert_eq!(next_every_due_ms(1_000, 10_000, 5_000), 11_000);
        assert_eq!(next_every_due_ms(1_000, 10_000, 11_000), 21_000);
        assert_eq!(next_every_due_ms(1_000, 10_000, 25_000), 31_000);
        assert_eq!(next_every_due_ms(10_000, 10_000, 5_000), 20_000);
        assert_eq!(next_every_due_ms(10_000, 0, 50_000), 10_000);
    }

    #[test]
    fn format_iso_in_tz_formats_utc_offsets_and_dst() {
        let winter = ts_ms("2026-12-20T14:00:00Z");
        let summer = ts_ms("2026-07-15T13:00:00Z");
        assert_eq!(format_iso_in_tz(winter, "UTC"), "2026-12-20T14:00:00Z");
        assert_eq!(
            format_iso_in_tz(winter + 250, "UTC"),
            "2026-12-20T14:00:00.250Z"
        );
        assert_eq!(
            format_iso_in_tz(winter, "Europe/Istanbul"),
            "2026-12-20T17:00:00+03:00"
        );
        assert_eq!(
            format_iso_in_tz(winter, "America/New_York"),
            "2026-12-20T09:00:00-05:00"
        );
        assert_eq!(
            format_iso_in_tz(summer, "America/New_York"),
            "2026-07-15T09:00:00-04:00"
        );
        assert_eq!(
            format_iso_in_tz(winter, "+05:30"),
            "2026-12-20T19:30:00+05:30"
        );
    }
}
