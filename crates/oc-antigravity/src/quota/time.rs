//! Allocation-free RFC 3339 timestamp parser for Cloud Code Assist quota reset times.

/// Parse an RFC 3339 timestamp string (`YYYY-MM-DDTHH:MM:SSZ`, fractional seconds, or
/// `±HH:MM` offset) into epoch milliseconds without extra dependencies.
///
/// Fractional digits are consumed char-by-char so a non-ASCII code point can never split a
/// UTF-8 boundary, and clock/offset components are range-checked instead of overflowing.
#[must_use]
pub fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    let (body, offset_ms) = if let Some(rest) = trimmed.strip_suffix('Z') {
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

    let (date_part, time_part) = body.split_once('T').or_else(|| body.split_once(' '))?;
    let mut d_parts = date_part.split('-');
    let year: i64 = d_parts.next()?.parse().ok()?;
    let month: i64 = d_parts.next()?.parse().ok()?;
    let day: i64 = d_parts.next()?.parse().ok()?;
    if d_parts.next().is_some() {
        return None;
    }

    let (hms, frac_ms) = if let Some((left, frac)) = time_part.split_once('.') {
        let mut padded = String::with_capacity(3);
        for ch in frac.chars().take(3) {
            if ch.is_ascii_digit() {
                padded.push(ch);
            }
        }
        while padded.len() < 3 {
            padded.push('0');
        }
        (left, padded.parse::<i64>().unwrap_or(0))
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
    let utc_ms = days * 86_400_000 + hour * 3_600_000 + minute * 60_000 + second * 1_000 + frac_ms
        - offset_ms;
    Some(utc_ms)
}

fn parse_tz_offset_ms(raw: &str, sign: i64) -> Option<i64> {
    let (h, m) = raw.split_once(':')?;
    let hours: i64 = h.parse().ok()?;
    let mins: i64 = m.parse().ok()?;
    if !(0..=23).contains(&hours) || !(0..=59).contains(&mins) {
        return None;
    }
    Some(sign * (hours * 3_600_000 + mins * 60_000))
}

fn days_from_civil(year: i64, month: i64, day: i64) -> Option<i64> {
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let y = year - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    Some(era * 146_097 + doe - 719_468)
}
