//! Official `account/rateLimits/read` quota parsing for `CodexAppServerDriver`.

use std::time::{SystemTime, UNIX_EPOCH};

use escape_types::{ExternalAgentUsageSnapshot, ExternalAgentUsageWindow};
use serde_json::Value;

fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

fn format_window_label(prefix: &str, mins: Option<i64>) -> String {
    match mins {
        Some(m) if m > 0 && m % 1440 == 0 => format!("{prefix} ({}d)", m / 1440),
        Some(m) if m > 0 && m % 60 == 0 => format!("{prefix} ({}h)", m / 60),
        Some(m) if m > 0 => format!("{prefix} ({m}m)"),
        _ => prefix.to_owned(),
    }
}

fn parse_window(id: &str, base_label: &str, raw: &Value) -> Option<ExternalAgentUsageWindow> {
    let used = raw.get("usedPercent")?.as_f64()?;
    if !used.is_finite() {
        return None;
    }
    let window_duration_mins = raw.get("windowDurationMins").and_then(Value::as_i64);
    let resets_at = raw.get("resetsAt").and_then(Value::as_i64);
    Some(ExternalAgentUsageWindow {
        id: id.to_owned(),
        label: format_window_label(base_label, window_duration_mins),
        used_percent: used.clamp(0.0, 100.0),
        resets_at,
        window_duration_mins,
    })
}

fn push_snapshot_windows(
    prefix: &str,
    label: &str,
    snap: &Value,
    out: &mut Vec<ExternalAgentUsageWindow>,
) {
    if let Some(primary) = snap
        .get("primary")
        .and_then(|v| (!v.is_null()).then_some(v))
        && let Some(win) = parse_window(
            &format!("{prefix}-primary"),
            &format!("{label} primary"),
            primary,
        )
    {
        out.push(win);
    }
    if let Some(secondary) = snap
        .get("secondary")
        .and_then(|v| (!v.is_null()).then_some(v))
        && let Some(win) = parse_window(
            &format!("{prefix}-secondary"),
            &format!("{label} secondary"),
            secondary,
        )
    {
        out.push(win);
    }
}

/// Parses a `codex app-server` `account/rateLimits/read` JSON-RPC result into an
/// honest [`ExternalAgentUsageSnapshot`].
pub(super) fn parse_codex_rate_limits(result: &Value) -> ExternalAgentUsageSnapshot {
    let checked_at = now_epoch_ms();
    let Some(root) = result.get("rateLimits").filter(|v| v.is_object()) else {
        return ExternalAgentUsageSnapshot {
            available: false,
            checked_at,
            plan_type: None,
            message: Some("Codex did not return rate-limit data.".to_owned()),
            windows: Vec::new(),
        };
    };
    let plan_type = root
        .get("planType")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut windows = Vec::new();
    let primary_label = root
        .get("limitName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Codex");
    push_snapshot_windows("codex", primary_label, root, &mut windows);
    if let Some(by_id) = result.get("rateLimitsByLimitId").and_then(Value::as_object) {
        for (limit_id, snap) in by_id {
            if Some(limit_id.as_str()) == root.get("limitId").and_then(Value::as_str) {
                continue;
            }
            let name = snap
                .get("limitName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(limit_id.as_str());
            push_snapshot_windows(limit_id, name, snap, &mut windows);
        }
    }
    let available = !windows.is_empty();
    let message = (!available).then(|| "No active Codex rate-limit windows reported.".to_owned());
    ExternalAgentUsageSnapshot {
        available,
        checked_at,
        plan_type,
        message,
        windows,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_codex_rate_limits_and_clamps_percent() {
        let payload = json!({
            "rateLimits": {
                "limitId": "default",
                "limitName": "Codex",
                "planType": "plus",
                "primary": { "usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1_798_800_000 },
                "secondary": { "usedPercent": 120, "windowDurationMins": 10080, "resetsAt": 1_799_000_000 }
            }
        });
        let snap = parse_codex_rate_limits(&payload);
        assert!(snap.available);
        assert_eq!(snap.plan_type.as_deref(), Some("plus"));
        assert_eq!(snap.windows.len(), 2);
        assert_eq!(snap.windows[0].label, "Codex primary (5h)");
        assert!((snap.windows[0].used_percent - 42.0).abs() < f64::EPSILON);
        assert_eq!(snap.windows[1].label, "Codex secondary (7d)");
        assert!((snap.windows[1].used_percent - 100.0).abs() < f64::EPSILON);
    }
}
