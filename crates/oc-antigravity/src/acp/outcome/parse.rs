//! Error payload parsing and Go-duration / RFC3339 timestamp utilities for ACP turn outcomes.

use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

#[derive(Debug)]
pub(super) struct ParsedApiError {
    pub(super) http_status: u16,
    pub(super) message: String,
    pub(super) status_name: String,
}

pub(super) struct ValidationRequiredInfo {
    pub(super) url: Option<String>,
}

/// Parses either `Error NNN, Message: ..., Status: SSS` or `STATUS (code NNN): message`.
pub(super) fn parse_api_error(text: &str) -> Option<ParsedApiError> {
    if let Some(pos) = text.find("Error ")
        && let Some(parsed) = parse_go_api_error(&text[pos..])
    {
        return Some(parsed);
    }
    parse_status_code_error(text)
}

fn parse_go_api_error(slice: &str) -> Option<ParsedApiError> {
    let rest = slice.strip_prefix("Error ")?;
    let code_str = rest.get(0..3)?;
    let http_status = code_str.parse::<u16>().ok()?;
    let after_code = rest.get(3..)?.strip_prefix(", Message: ")?;
    let status_marker = ", Status: ";
    let msg_end = after_code.find(status_marker)?;
    let message = after_code[..msg_end].trim().to_owned();
    let after_status = &after_code[msg_end + status_marker.len()..];
    let status_end = after_status
        .find([',', '\n', '\r'])
        .unwrap_or(after_status.len());
    let status_name = after_status[..status_end].trim().to_owned();
    if status_name.is_empty() {
        return None;
    }
    Some(ParsedApiError {
        http_status,
        message,
        status_name,
    })
}

fn parse_status_code_error(text: &str) -> Option<ParsedApiError> {
    let marker = " (code ";
    for (idx, _) in text.match_indices(marker) {
        let prefix = &text[..idx];
        let status_start = prefix
            .rfind(|c: char| !c.is_ascii_uppercase() && c != '_')
            .map_or(0, |p| p + 1);
        let status_name = &prefix[status_start..];
        if status_name.is_empty() {
            continue;
        }
        let after = &text[idx + marker.len()..];
        let Some(code_str) = after.get(0..3) else {
            continue;
        };
        let Ok(http_status) = code_str.parse::<u16>() else {
            continue;
        };
        let Some(msg_tail) = after.get(3..)?.strip_prefix("): ") else {
            continue;
        };
        let msg_end = msg_tail.find(['\n', '\r']).unwrap_or(msg_tail.len());
        return Some(ParsedApiError {
            http_status,
            message: msg_tail[..msg_end].trim().to_owned(),
            status_name: status_name.to_owned(),
        });
    }
    None
}

pub(super) fn contains_quota_exhausted(text: &str) -> bool {
    if let Some(idx) = text.find("QUOTA_EXHAUSTED") {
        let prefix = &text[..idx];
        return prefix.ends_with("reason:")
            || prefix.ends_with("reason: ")
            || prefix.ends_with("reason\":\"")
            || prefix.ends_with("reason\": \"");
    }
    false
}

pub(super) fn is_invalid_thinking_signature(text: &str) -> bool {
    text.contains(".thinking.signature: Field required")
        || text.contains(": Invalid `signature` in `thinking` block")
}

/// Scans balanced JSON objects starting at `"error"` keys for 403 `PERMISSION_DENIED` + `VALIDATION_REQUIRED`.
pub(super) fn extract_validation_required(text: &str) -> Option<ValidationRequiredInfo> {
    for (idx, _) in text.match_indices('{') {
        let Some(json_slice) = balanced_json_object(&text[idx..]) else {
            continue;
        };
        let Ok(val) = serde_json::from_str::<Value>(json_slice) else {
            continue;
        };
        let Some(err) = val.get("error").and_then(Value::as_object) else {
            continue;
        };
        if err.get("code").and_then(Value::as_i64) != Some(403)
            || err.get("status").and_then(Value::as_str) != Some("PERMISSION_DENIED")
        {
            continue;
        }
        let Some(details) = err.get("details").and_then(Value::as_array) else {
            continue;
        };
        for detail in details {
            let Some(obj) = detail.as_object() else {
                continue;
            };
            if obj.get("@type").and_then(Value::as_str)
                == Some("type.googleapis.com/google.rpc.ErrorInfo")
                && obj.get("domain").and_then(Value::as_str) == Some("cloudcode-pa.googleapis.com")
                && obj.get("reason").and_then(Value::as_str) == Some("VALIDATION_REQUIRED")
            {
                let url = obj
                    .get("metadata")
                    .and_then(Value::as_object)
                    .and_then(|m| m.get("validation_url"))
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|s| s.starts_with("https://"))
                    .map(str::to_owned);
                return Some(ValidationRequiredInfo { url });
            }
        }
    }
    None
}

fn balanced_json_object(slice: &str) -> Option<&str> {
    let mut depth = 0_usize;
    let mut in_str = false;
    let mut escaped = false;
    for (idx, ch) in slice.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if ch == '\\' {
                escaped = true;
            } else if ch == '"' {
                in_str = false;
            }
            continue;
        }
        match ch {
            '"' => in_str = true,
            '{' => depth += 1,
            '}' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    return Some(&slice[..=idx]);
                }
            }
            _ => {}
        }
    }
    None
}

pub(super) fn extract_reset_at(text: &str, now_epoch_ms: Option<i64>) -> Option<String> {
    if let Some(ts) = find_field_token(text, "quotaResetTimeStamp")
        && parse_rfc3339_utc_ms(&ts).is_some()
    {
        return Some(ts);
    }
    let delay = find_field_token(text, "quotaResetDelay")
        .or_else(|| find_field_token(text, "retryDelay"))
        .or_else(|| find_resets_in_duration(text))?;
    let now_ms = now_epoch_ms?;
    let delay_ms = parse_go_duration_ms(&delay)?;
    if delay_ms <= 0 {
        return None;
    }
    epoch_ms_to_rfc3339(now_ms.saturating_add(delay_ms))
}

fn find_field_token(text: &str, key: &str) -> Option<String> {
    let idx = text.find(key)?;
    let after = &text[idx + key.len()..];
    let after = after.trim_start_matches(['"', ' ', ':']);
    let end = after
        .find(|c: char| c.is_whitespace() || matches!(c, ']' | '"' | ',' | '}'))
        .unwrap_or(after.len());
    let token = &after[..end];
    (!token.is_empty()).then(|| token.to_owned())
}

fn find_resets_in_duration(text: &str) -> Option<String> {
    let idx = text.find("Resets in ")?;
    let after = &text[idx + "Resets in ".len()..];
    let end = after
        .find(|c: char| !c.is_ascii_alphanumeric() && c != '.' && c != 'µ' && c != 'μ')
        .unwrap_or(after.len());
    let raw = after[..end].trim_end_matches('.');
    (!raw.is_empty()).then(|| raw.to_owned())
}

/// Parses a composite Go duration (`1h2m3.5s`, `4m42s`, `500ms`, `250µs`) to milliseconds.
#[must_use]
pub fn parse_go_duration_ms(input: &str) -> Option<i64> {
    let mut total_ms = 0.0_f64;
    let mut matched = false;
    let mut rest = input;
    while !rest.is_empty() {
        let num_end = rest
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(rest.len());
        if num_end == 0 {
            return None;
        }
        let val: f64 = rest[..num_end].parse().ok()?;
        rest = &rest[num_end..];
        let unit_len = rest
            .find(|c: char| c.is_ascii_digit() || c == '.')
            .unwrap_or(rest.len());
        let unit = &rest[..unit_len];
        let mult = match unit {
            "ns" => 1e-6,
            "us" | "µs" | "μs" => 1e-3,
            "ms" => 1.0,
            "s" => 1_000.0,
            "m" => 60_000.0,
            "h" => 3_600_000.0,
            _ => return None,
        };
        total_ms += val * mult;
        matched = true;
        rest = &rest[unit_len..];
    }
    if !matched || !total_ms.is_finite() {
        return None;
    }
    #[allow(clippy::cast_possible_truncation)]
    Some(total_ms.round() as i64)
}

pub(super) fn current_epoch_ms() -> Option<i64> {
    let d = SystemTime::now().duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(d.as_millis()).ok()
}

/// Parses an RFC 3339 timestamp (`YYYY-MM-DDTHH:MM:SS[.fff][Z|+00:00]`) to UTC epoch milliseconds.
#[must_use]
pub fn parse_rfc3339_utc_ms(s: &str) -> Option<i64> {
    let (date_part, time_part) = s.trim().split_once('T')?;
    let mut d = date_part.split('-');
    let year: i64 = d.next()?.parse().ok()?;
    let month: u32 = d.next()?.parse().ok()?;
    let day: u32 = d.next()?.parse().ok()?;
    if d.next().is_some() || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    let (time_body, offset_ms) = if let Some(stripped) = time_part.strip_suffix('Z') {
        (stripped, 0_i64)
    } else {
        let pos = time_part.rfind(['+', '-'])?;
        let sign = if &time_part[pos..=pos] == "+" {
            1_i64
        } else {
            -1_i64
        };
        let (hh, mm) = time_part[pos + 1..].split_once(':')?;
        let off_h: i64 = hh.parse().ok()?;
        let off_m: i64 = mm.parse().ok()?;
        (
            &time_part[..pos],
            sign * (off_h * 3_600_000 + off_m * 60_000),
        )
    };
    let (hms, frac_ms) = match time_body.split_once('.') {
        Some((hms, frac)) => {
            let digits: String = frac.chars().take(3).collect();
            let padded = format!("{digits:0<3}");
            (hms, padded.parse::<i64>().ok()?)
        }
        None => (time_body, 0),
    };
    let mut t = hms.split(':');
    let hour: i64 = t.next()?.parse().ok()?;
    let min: i64 = t.next()?.parse().ok()?;
    let sec: i64 = t.next()?.parse().ok()?;
    if t.next().is_some()
        || !(0..=23).contains(&hour)
        || !(0..=59).contains(&min)
        || !(0..=60).contains(&sec)
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let utc_ms = days * 86_400_000 + (hour * 3600 + min * 60 + sec) * 1000 + frac_ms - offset_ms;
    Some(utc_ms)
}

/// Formats UTC epoch milliseconds as ISO-8601 `YYYY-MM-DDTHH:MM:SSZ`.
#[must_use]
pub fn epoch_ms_to_rfc3339(epoch_ms: i64) -> Option<String> {
    let total_secs = epoch_ms.div_euclid(1_000);
    let rem_ms = epoch_ms.rem_euclid(1_000);
    let days = total_secs.div_euclid(86_400);
    let secs_of_day = total_secs.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    let hour = secs_of_day / 3600;
    let min = (secs_of_day % 3600) / 60;
    let sec = secs_of_day % 60;
    if rem_ms == 0 {
        Some(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}Z"
        ))
    } else {
        Some(format!(
            "{year:04}-{month:02}-{day:02}T{hour:02}:{min:02}:{sec:02}.{rem_ms:03}Z"
        ))
    }
}

const fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = year - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let m = month as i64;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day as i64 - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

const fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let yr = y + if m <= 2 { 1 } else { 0 };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    (yr, m as u32, d as u32)
}
