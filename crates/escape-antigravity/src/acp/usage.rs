//! Account quota inspection via isolated `agy usage --json` (v1.5.22+).
//!
//! Runs only when explicitly triggered by the user (Settings UI "Refresh" or
//! `escape-agent auth acp usage`). Copies only the active OAuth token into the
//! dedicated `usage-home` sandbox via [`AntigravityProfile::sync_usage_token`]
//! so the live daemon directory is never mutated or raced.

use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use tokio::process::Command;

use super::discovery::{AntigravityRuntime, RuntimeVersion};
use super::outcome::{epoch_ms_to_rfc3339, parse_rfc3339_utc_ms};
use super::profile::{AntigravityAuthMethod, AntigravityProfile};

/// Minimum `agy` CLI version implementing `agy usage --json`.
pub const ANTIGRAVITY_USAGE_MIN_VERSION: RuntimeVersion = RuntimeVersion::new(1, 5, 22);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Window bucket kind matching `GET /api/quotas` window model.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UsageWindowKind {
    /// 5-hour rolling session bucket.
    Session,
    /// 7-day weekly bucket.
    Weekly,
    /// Any additional provider bucket window.
    Other,
}

/// Normalized quota usage bucket reported by `agy usage --json`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravityUsageWindow {
    /// Bucket identifier (`gemini-pro-5h`, etc.).
    pub id: String,
    /// Window classification (`session`, `weekly`, `other`).
    pub kind: UsageWindowKind,
    /// Human-readable label (`Gemini · 5-hour`).
    pub label: String,
    /// Percentage used (`0.0..=100.0`).
    pub used_percent: f64,
    /// UTC RFC3339 reset timestamp when non-epoch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
    /// Window duration in minutes (`300` for 5h, `10080` for weekly).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_duration_mins: Option<u64>,
}

/// Complete usage report returned by [`probe_usage`] or [`parse_usage_json`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AntigravityUsageReport {
    /// Whether live quota buckets were successfully read.
    pub available: bool,
    /// UTC RFC3339 timestamp when this check ran.
    pub checked_at: String,
    /// Machine reason when `available == false` (`unsupported`, `probe_failed`, `signed_out`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// Human-readable explanation when unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// Ordered usage windows (`session` before `weekly`, then `other`).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub windows: Vec<AntigravityUsageWindow>,
}

#[derive(Debug, Deserialize)]
struct RawUsageOutput {
    status: String,
    command: RawUsageCommand,
}

#[derive(Debug, Deserialize)]
struct RawUsageCommand {
    name: String,
    data: RawUsageData,
}

#[derive(Debug, Deserialize)]
struct RawUsageData {
    #[serde(default)]
    groups: Vec<RawUsageGroup>,
}

#[derive(Debug, Deserialize)]
struct RawUsageGroup {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    buckets: Vec<RawUsageBucket>,
}

#[derive(Debug, Deserialize)]
struct RawUsageBucket {
    id: String,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    window: Option<String>,
    #[serde(default)]
    remaining_fraction: Option<f64>,
    #[serde(default)]
    reset_time: Option<String>,
}

/// Parses raw `agy usage --json` stdout into a normalized [`AntigravityUsageReport`].
#[must_use]
pub fn parse_usage_json(stdout: &str, checked_at: String) -> AntigravityUsageReport {
    let Ok(parsed) = serde_json::from_str::<RawUsageOutput>(stdout.trim()) else {
        return unavailable(
            checked_at,
            "probe_failed",
            "Could not parse Antigravity usage output.",
        );
    };
    if parsed.status != "SUCCESS" || parsed.command.name != "usage" {
        return unavailable(
            checked_at,
            "probe_failed",
            "Could not read Antigravity limits. Refresh to retry.",
        );
    }

    let mut windows = Vec::new();
    for group in parsed.command.data.groups {
        let group_name = group
            .name
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("Antigravity");
        for bucket in group.buckets {
            let Some(fraction) = bucket.remaining_fraction.filter(|f| f.is_finite()) else {
                continue;
            };
            let (kind, win_label, duration_mins) = match bucket.window.as_deref() {
                Some("5h") => (UsageWindowKind::Session, "5-hour", Some(5 * 60)),
                Some("weekly") => (UsageWindowKind::Weekly, "Weekly", Some(7 * 24 * 60)),
                _ => (
                    UsageWindowKind::Other,
                    bucket
                        .name
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("Quota"),
                    None,
                ),
            };
            // An untouched bucket reports the Unix epoch (`<= 0`): window has not started.
            let resets_at = bucket
                .reset_time
                .as_deref()
                .and_then(parse_rfc3339_utc_ms)
                .filter(|&ms| ms > 0)
                .and_then(epoch_ms_to_rfc3339);
            let used_percent = ((1.0 - fraction) * 100.0).clamp(0.0, 100.0);
            windows.push(AntigravityUsageWindow {
                id: bucket.id,
                kind,
                label: format!("{group_name} · {win_label}"),
                used_percent,
                resets_at,
                window_duration_mins: duration_mins,
            });
        }
    }

    if windows.is_empty() {
        return unavailable(
            checked_at,
            "probe_failed",
            "Antigravity did not return usable quota information.",
        );
    }
    windows.sort_by_key(|w| match w.kind {
        UsageWindowKind::Session => (0_u8, w.label.clone()),
        UsageWindowKind::Weekly => (1_u8, w.label.clone()),
        UsageWindowKind::Other => (2_u8, w.label.clone()),
    });
    AntigravityUsageReport {
        available: true,
        checked_at,
        reason: None,
        message: None,
        windows,
    }
}

/// Runs `agy usage --json` once inside the isolated `usage-home` environment.
pub async fn probe_usage(
    runtime: &AntigravityRuntime,
    profile: &AntigravityProfile,
    auth_method: AntigravityAuthMethod,
    extra_env: &[(String, String)],
) -> AntigravityUsageReport {
    let checked_at = now_rfc3339();
    if !matches!(
        auth_method,
        AntigravityAuthMethod::OAuthPersonal | AntigravityAuthMethod::OAuthBusiness
    ) {
        return AntigravityUsageReport {
            available: false,
            checked_at,
            reason: Some("unsupported".to_owned()),
            message: Some(
                "Only Google account sign-ins expose Antigravity account quotas.".to_owned(),
            ),
            windows: Vec::new(),
        };
    }
    if !runtime.version.at_least(ANTIGRAVITY_USAGE_MIN_VERSION) {
        return unavailable(
            checked_at,
            "unsupported",
            format!(
                "Update Antigravity to {ANTIGRAVITY_USAGE_MIN_VERSION} or newer to see limits."
            ),
        );
    }
    let sync_profile = profile.clone();
    match tokio::task::spawn_blocking(move || sync_profile.sync_usage_token()).await {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => {
            return unavailable(
                checked_at,
                "signed_out",
                "Sign in with Google to see Antigravity limits.",
            );
        }
        Ok(Err(err)) => {
            return unavailable(
                checked_at,
                "probe_failed",
                format!("Could not prepare usage token: {err}"),
            );
        }
        Err(err) => {
            return unavailable(
                checked_at,
                "probe_failed",
                format!("Usage token task failed: {err}"),
            );
        }
    }

    let mut env = profile.usage_env();
    env.extend(extra_env.iter().cloned());
    let mut command = Command::new(&runtime.program);
    command
        .args(["usage", "--json"])
        .current_dir(&profile.usage_home)
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tokio::time::timeout(Duration::from_secs(30), command.output()).await;

    let Ok(output) = output else {
        return unavailable(
            checked_at,
            "probe_failed",
            "Antigravity usage probe timed out.",
        );
    };
    let Ok(out) = output else {
        return unavailable(
            checked_at,
            "probe_failed",
            "Could not start Antigravity usage probe.",
        );
    };
    if out.status.success() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        return parse_usage_json(&stdout, checked_at);
    }
    let stderr = String::from_utf8_lossy(&out.stderr);
    if stderr.to_ascii_lowercase().contains("please sign in") {
        unavailable(
            checked_at,
            "signed_out",
            "Sign in with Google to see Antigravity limits.",
        )
    } else {
        unavailable(
            checked_at,
            "probe_failed",
            "Could not read Antigravity limits. Refresh to retry.",
        )
    }
}

fn unavailable(
    checked_at: String,
    reason: &str,
    message: impl Into<String>,
) -> AntigravityUsageReport {
    AntigravityUsageReport {
        available: false,
        checked_at,
        reason: Some(reason.to_owned()),
        message: Some(message.into()),
        windows: Vec::new(),
    }
}

fn now_rfc3339() -> String {
    let ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_millis()).ok())
        .unwrap_or(0);
    epoch_ms_to_rfc3339(ms).unwrap_or_else(|| "1970-01-01T00:00:00Z".to_owned())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use super::*;
    use crate::acp::discovery::RuntimeSource;
    use crate::acp::profile::{AntigravityAuthConfig, AntigravityProfile};
    use tempfile::tempdir;

    #[test]
    fn parses_usage_json_drops_epoch_resets_and_clamps_percentages() {
        let raw = r#"{
            "status": "SUCCESS",
            "command": {
                "name": "usage",
                "data": {
                    "groups": [
                        {
                            "name": "Gemini",
                            "buckets": [
                                {
                                    "id": "g-week",
                                    "window": "weekly",
                                    "remaining_fraction": 0.25,
                                    "reset_time": "2026-06-08T00:00:00Z"
                                },
                                {
                                    "id": "g-5h",
                                    "window": "5h",
                                    "remaining_fraction": 1.0,
                                    "reset_time": "1970-01-01T00:00:00Z"
                                }
                            ]
                        }
                    ]
                }
            }
        }"#;
        let report = parse_usage_json(raw, "2026-06-01T12:00:00Z".to_owned());
        assert!(report.available);
        assert_eq!(report.windows.len(), 2);
        // 5-hour session window sorts first
        assert_eq!(report.windows[0].kind, UsageWindowKind::Session);
        assert!((report.windows[0].used_percent - 0.0).abs() < f64::EPSILON);
        assert_eq!(report.windows[0].resets_at, None);
        assert_eq!(report.windows[0].window_duration_mins, Some(300));
        // Weekly sorted second
        assert_eq!(report.windows[1].kind, UsageWindowKind::Weekly);
        assert!((report.windows[1].used_percent - 75.0).abs() < f64::EPSILON);
        assert_eq!(
            report.windows[1].resets_at.as_deref(),
            Some("2026-06-08T00:00:00Z")
        );
    }

    #[tokio::test]
    async fn probe_usage_reports_signed_out_when_no_token_exists() {
        let tmp = tempdir().expect("tempdir");
        let profile = AntigravityProfile::for_instance(tmp.path(), "test-profile");
        profile
            .prepare(&AntigravityAuthConfig::default(), Some(tmp.path()))
            .expect("prepare");
        let runtime = AntigravityRuntime {
            program: PathBuf::from("/usr/bin/true"),
            source: RuntimeSource::Managed,
            version: RuntimeVersion::new(1, 5, 22),
        };
        let report = probe_usage(
            &runtime,
            &profile,
            AntigravityAuthMethod::OAuthPersonal,
            &[],
        )
        .await;
        assert!(!report.available);
        assert_eq!(report.reason.as_deref(), Some("signed_out"));
    }
}
