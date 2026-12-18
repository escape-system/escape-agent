//! Allocation-free RFC 3339 timestamp parser for Cloud Code Assist quota reset times.

/// Parse an RFC 3339 timestamp string (`YYYY-MM-DDTHH:MM:SSZ`, fractional seconds, or
/// `±HH:MM` offset) into epoch milliseconds without extra dependencies.
///
/// Fractional digits are consumed char-by-char so a non-ASCII code point can never split a
/// UTF-8 boundary, and clock/offset components are range-checked instead of overflowing.
#[must_use]
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let (body, offset_ms) = if let Some(rest) = trimmed
        .strip_suffix('Z')
        .or_else(|| trimmed.strip_suffix('z'))
    {
        (rest, 0_i64)
    } else if let Some(plus) = trimmed.rfind('+')
        && plus > 10
    {
        let offset = parse_tz_offset_ms(&trimmed[plus + 1..], 1)?;
        (&trimmed[..plus], offset)
    } else if let Some(minus) = trimmed.rfind('-')
        && minus > 10
    {
        let offset = parse_tz_offset_ms(&trimmed[minus + 1..], -1)?;
        (&trimmed[..minus], offset)
    } else {
        return None;
    };

    let (date_part, time_part) = body
        .split_once('T')
        .or_else(|| body.split_once('t'))
        .or_else(|| body.split_once(' '))?;
    let mut d_parts = date_part.split('-');
    let year_raw = d_parts.next()?;
    let year: i64 = year_raw.parse().ok()?;
    let month: i64 = d_parts.next()?.parse().ok()?;
    let day: i64 = d_parts.next()?.parse().ok()?;
    if d_parts.next().is_some() {
        return None;
    }

    let (hms, frac_ms) = if let Some((left, frac)) = time_part.split_once('.') {
        if frac.is_empty() || !frac.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let mut padded = String::with_capacity(3);
        padded.extend(frac.chars().take(3));
        while padded.len() < 3 {
            padded.push('0');
        }
        (left, padded.parse::<i64>().ok()?)
    } else {
        (time_part, 0)
    };
    let mut t_parts = hms.split(':');
    let hour: i64 = t_parts.next()?.parse().ok()?;
    let minute: i64 = t_parts.next()?.parse().ok()?;
    let second: i64 = t_parts.next()?.parse().ok()?;
    if t_parts.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&minute)
        || !(0..=60).contains(&second)
    {
        return None;
    }

    let days = days_from_civil(year, month, day)?;
    let day_ms = days.checked_mul(86_400_000)?;
    let time_ms = hour * 3_600_000 + minute * 60_000 + second * 1_000 + frac_ms;
    day_ms.checked_add(time_ms)?.checked_sub(offset_ms)
}

fn parse_tz_offset_ms(raw: &str, sign: i64) -> Option<i64> {
    let (h, m) = raw.split_once(':')?;
    if !h.bytes().all(|b| b.is_ascii_digit()) || !m.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let hours: i64 = h.parse().ok()?;
    let mins: i64 = m.parse().ok()?;
    if !(0..=23).contains(&hours) || !(0..=59).contains(&mins) {
        return None;
    }
    Some(sign * (hours * 3_600_000 + mins * 60_000))
}

const fn max_days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            let leap = (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0);
            if leap { 29 } else { 28 }
        }
        _ => 0,
    }
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let max_day = max_days_in_month(year, month);
    if !(1..=max_day).contains(&day) {
        return None;
    }
    let y = year.checked_sub(i64::from(month <= 2))?;
    let era = y.div_euclid(400);
    let yoe = y.rem_euclid(400);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era.checked_mul(146_097)?
        .checked_add(doe)?
        .checked_sub(719_468)
}
