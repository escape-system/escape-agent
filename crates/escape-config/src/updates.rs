//! Typed `updates` configuration controlling automatic GitHub Releases self-updates.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Public GitHub repository pinned for self-updates.
pub const DEFAULT_UPDATE_REPO: &str = "escape-system/escape-agent";
/// Default poll interval between conditional GitHub Release checks (30 min).
pub const DEFAULT_CHECK_INTERVAL_SECONDS: u64 = 1_800;
/// Lower bound for poll interval to protect GitHub's unauthenticated rate limit.
pub const MIN_CHECK_INTERVAL_SECONDS: u64 = 300;
/// Default graceful drain window before snapshotting active sessions for update.
pub const DEFAULT_DRAIN_GRACE_SECONDS: u64 = 30;
/// Default post-restart watchdog health deadline before automatic rollback.
pub const DEFAULT_HEALTH_TIMEOUT_SECONDS: u64 = 60;
/// Default number of timestamped binary/UI backups kept alongside the target.
pub const DEFAULT_KEEP_BACKUPS: usize = 2;

/// Release channel tracked by the self-updater.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateChannel {
    /// Latest non-prerelease GitHub Release (`/releases/latest`).
    #[default]
    Stable,
    /// Include prereleases (`vX.Y.Z-rc.1`, etc.).
    Prerelease,
}

impl UpdateChannel {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "stable" | "latest" => Some(Self::Stable),
            "prerelease" | "pre" | "beta" | "nightly" => Some(Self::Prerelease),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Prerelease => "prerelease",
        }
    }
}

/// When a verified staged update is allowed to swap and restart the server.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateApplyPolicy {
    /// Wait until zero active sessions, jobs, or deploys remain.
    IdleOnly,
    /// Drain briefly, then snapshot exact live state, swap, restart, and resume verbatim.
    #[default]
    IdleOrCheckpoint,
    /// Check and notify only; require explicit apply via HTTP/CLI/UI.
    NotifyOnly,
}

impl UpdateApplyPolicy {
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "idle_only" | "idle-only" | "idle" => Some(Self::IdleOnly),
            "idle_or_checkpoint" | "idle-or-checkpoint" | "checkpoint" | "immediate" => {
                Some(Self::IdleOrCheckpoint)
            }
            "notify_only" | "notify-only" | "notify" | "manual" => Some(Self::NotifyOnly),
            _ => None,
        }
    }

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::IdleOnly => "idle_only",
            Self::IdleOrCheckpoint => "idle_or_checkpoint",
            Self::NotifyOnly => "notify_only",
        }
    }
}

/// Consolidated live `updates` configuration extracted from the merged document.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdatesConfig {
    pub enabled: bool,
    pub auto_update: bool,
    pub channel: UpdateChannel,
    pub check_interval_seconds: u64,
    pub apply_policy: UpdateApplyPolicy,
    pub drain_grace_seconds: u64,
    pub health_timeout_seconds: u64,
    pub keep_backups: usize,
}

impl Default for UpdatesConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            auto_update: true,
            channel: UpdateChannel::Stable,
            check_interval_seconds: DEFAULT_CHECK_INTERVAL_SECONDS,
            apply_policy: UpdateApplyPolicy::IdleOrCheckpoint,
            drain_grace_seconds: DEFAULT_DRAIN_GRACE_SECONDS,
            health_timeout_seconds: DEFAULT_HEALTH_TIMEOUT_SECONDS,
            keep_backups: DEFAULT_KEEP_BACKUPS,
        }
    }
}

impl UpdatesConfig {
    /// Parse `updates` from a merged config document.
    #[must_use]
    pub fn from_merged(merged: &Value) -> Self {
        let mut cfg = Self::default();
        let Some(section) = merged.get("updates").and_then(Value::as_object) else {
            return cfg;
        };
        if let Some(v) = section.get("enabled").and_then(Value::as_bool) {
            cfg.enabled = v;
        }
        if let Some(v) = section.get("auto_update").and_then(Value::as_bool) {
            cfg.auto_update = v;
        }
        if let Some(v) = section
            .get("channel")
            .and_then(Value::as_str)
            .and_then(UpdateChannel::parse)
        {
            cfg.channel = v;
        }
        if let Some(v) = section
            .get("check_interval_seconds")
            .and_then(Value::as_u64)
        {
            cfg.check_interval_seconds = v.max(MIN_CHECK_INTERVAL_SECONDS);
        }
        if let Some(v) = section
            .get("apply_policy")
            .and_then(Value::as_str)
            .and_then(UpdateApplyPolicy::parse)
        {
            cfg.apply_policy = v;
        }
        if let Some(v) = section.get("drain_grace_seconds").and_then(Value::as_u64) {
            cfg.drain_grace_seconds = v.min(600);
        }
        if let Some(v) = section
            .get("health_timeout_seconds")
            .and_then(Value::as_u64)
        {
            cfg.health_timeout_seconds = v.clamp(10, 600);
        }
        if let Some(v) = section.get("keep_backups").and_then(Value::as_u64) {
            cfg.keep_backups = usize::try_from(v.clamp(1, 10)).unwrap_or(DEFAULT_KEEP_BACKUPS);
        }
        cfg
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn defaults_match_self_update_contract() {
        let cfg = UpdatesConfig::from_merged(&json!({}));
        assert!(cfg.enabled);
        assert!(cfg.auto_update);
        assert_eq!(cfg.channel, UpdateChannel::Stable);
        assert_eq!(cfg.check_interval_seconds, 1_800);
        assert_eq!(cfg.apply_policy, UpdateApplyPolicy::IdleOrCheckpoint);
        assert_eq!(cfg.drain_grace_seconds, 30);
        assert_eq!(cfg.health_timeout_seconds, 60);
        assert_eq!(cfg.keep_backups, 2);
    }

    #[test]
    fn parses_and_clamps_updates_section() {
        let cfg = UpdatesConfig::from_merged(&json!({
            "updates": {
                "enabled": true,
                "auto_update": false,
                "channel": "prerelease",
                "check_interval_seconds": 10,
                "apply_policy": "idle_only",
                "drain_grace_seconds": 9999,
                "health_timeout_seconds": 2,
                "keep_backups": 50
            }
        }));
        assert!(!cfg.auto_update);
        assert_eq!(cfg.channel, UpdateChannel::Prerelease);
        assert_eq!(cfg.check_interval_seconds, MIN_CHECK_INTERVAL_SECONDS);
        assert_eq!(cfg.apply_policy, UpdateApplyPolicy::IdleOnly);
        assert_eq!(cfg.drain_grace_seconds, 600);
        assert_eq!(cfg.health_timeout_seconds, 10);
        assert_eq!(cfg.keep_backups, 10);
    }
}
