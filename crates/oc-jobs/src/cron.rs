//! Pure-Rust conveyor timing & five-field cron evaluator.

use crate::error::JobError;
use crate::types::JobScheduleSpec;

const MINUTE_MS: i64 = 60_000;
const DAY_MS: i64 = 86_400_000;
const CRON_HORIZON_DAYS: i64 = 366 * 12;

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
        let offset = parse_zone_offset_ms(spec.tz.as_deref())?;
        return next_cron_after(expr, offset, now_ms);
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
        let mut slot = prev_due_ms.saturating_add(step);
        if slot <= now_ms {
            let missed = (now_ms - prev_due_ms) / step + 1;
            slot = prev_due_ms.saturating_add(missed.saturating_mul(step));
        }
        Some(slot)
    } else if let Some(expr) = spec.cron.as_deref() {
        let offset = parse_zone_offset_ms(spec.tz.as_deref())?;
        Some(next_cron_after(expr, offset, now_ms.max(prev_due_ms))?)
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

/// Parses `"UTC"` or numeric `"±HH:MM"` offset into milliseconds.
pub(crate) fn parse_zone_offset_ms(tz: Option<&str>) -> Result<i64, JobError> {
    let Some(raw) = tz.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok(0);
    };
    if raw.eq_ignore_ascii_case("utc") || raw.eq_ignore_ascii_case("z") {
        return Ok(0);
    }
    let sign = if let Some(rest) = raw.strip_prefix('+') {
        let _ = rest;
        1_i64
    } else if raw.starts_with('-') {
        -1_i64
    } else {
        return Err(JobError::InvalidSchedule(format!(
            "unsupported timezone `{raw}` (use UTC or +HH:MM/-HH:MM)"
        )));
    };
    let rest = &raw[1..];
    let (h, m) = rest
        .split_once(':')
        .ok_or_else(|| JobError::InvalidSchedule(format!("invalid timezone offset `{raw}`")))?;
    let hours: i64 = h
        .parse()
        .map_err(|_| JobError::InvalidSchedule(format!("invalid timezone hour `{raw}`")))?;
    let mins: i64 = m
        .parse()
        .map_err(|_| JobError::InvalidSchedule(format!("invalid timezone minute `{raw}`")))?;
    if hours > 23 || mins > 59 {
        return Err(JobError::InvalidSchedule(format!(
            "out-of-range timezone `{raw}`"
        )));
    }
    Ok(sign * (hours * 3_600_000 + mins * 60_000))
}

struct CronExpr {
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
        if fields.len() != 5 {
            return Err(JobError::InvalidSchedule(format!(
                "cron must have 5 fields, got `{expr}`"
            )));
        }
        let minutes = parse_field(fields[0], 0, 59, false)?;
        let hours = parse_field(fields[1], 0, 23, false)?;
        let days = parse_field(fields[2], 1, 31, false)?;
        let months = parse_field(fields[3], 1, 12, false)?;
        let weekdays = parse_field(fields[4], 0, 7, true)?;
        Ok(Self {
            minutes,
            hours,
            days,
            months,
            weekdays,
            dom_wildcard: fields[2] == "*",
            dow_wildcard: fields[4] == "*",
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
            if step == 0 || (val > end) {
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

fn next_cron_after(expr: &str, offset_ms: i64, after_ms: i64) -> Result<i64, JobError> {
    let cron = CronExpr::parse(expr)?;
    let start_local_min = (after_ms.saturating_add(offset_ms)).div_euclid(MINUTE_MS) + 1;
    let start_day = start_local_min.div_euclid(1_440);
    let min_in_start_day = u16::try_from(start_local_min.rem_euclid(1_440)).unwrap_or(0);

    for day_offset in 0..=CRON_HORIZON_DAYS {
        let day_index = start_day + day_offset;
        let (_year, month, day, weekday) = civil_from_epoch_days(day_index);
        if !cron.matches_day(month, day, weekday) {
            continue;
        }
        for &hour in &cron.hours {
            for &minute in &cron.minutes {
                let slot_in_day = u16::from(hour) * 60 + u16::from(minute);
                if day_offset == 0 && slot_in_day < min_in_start_day {
                    continue;
                }
                let local_ms = day_index * DAY_MS + i64::from(slot_in_day) * MINUTE_MS;
                return Ok(local_ms - offset_ms);
            }
        }
    }
    Err(JobError::InvalidSchedule(format!(
        "cron expression `{expr}` does not fire within 12 years"
    )))
}

/// Howard Hinnant's integer civil-from-days conversion (1970-01-01 = day 0, Thursday = 4).
fn civil_from_epoch_days(days: i64) -> (i64, u8, u8, u8) {
    let weekday = u8::try_from((days + 4).rem_euclid(7)).unwrap_or(0);
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);
    (
        year,
        u8::try_from(m).unwrap_or(1),
        u8::try_from(d).unwrap_or(1),
        weekday,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
}
