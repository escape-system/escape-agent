//! Durable state machine & atomic JSON persistence for self-updates (`docs/36-self-update.md`).

use std::ffi::OsString;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use escape_runtime::RuntimeUpdateSnapshot;
use escape_server::PendingPermissionSnapshot;
use serde::{Deserialize, Serialize};

/// Lifecycle phase persisted to `<data_dir>/update-state.json`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum UpdatePhase {
    #[default]
    Idle,
    Checking,
    Available,
    Downloading,
    Verifying,
    Staged,
    Draining,
    Snapshotting,
    Swapping,
    Restarting,
    HealthChecking,
    Resuming,
    Succeeded,
    RollingBack,
    RolledBack,
    Failed,
}

impl UpdatePhase {
    pub(crate) const fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Checking => "checking",
            Self::Available => "available",
            Self::Downloading => "downloading",
            Self::Verifying => "verifying",
            Self::Staged => "staged",
            Self::Draining => "draining",
            Self::Snapshotting => "snapshotting",
            Self::Swapping => "swapping",
            Self::Restarting => "restarting",
            Self::HealthChecking => "health_checking",
            Self::Resuming => "resuming",
            Self::Succeeded => "succeeded",
            Self::RollingBack => "rolling_back",
            Self::RolledBack => "rolled_back",
            Self::Failed => "failed",
        }
    }

    pub(crate) const fn is_in_flight(self) -> bool {
        matches!(
            self,
            Self::Checking
                | Self::Downloading
                | Self::Verifying
                | Self::Draining
                | Self::Snapshotting
                | Self::Swapping
                | Self::Restarting
                | Self::HealthChecking
                | Self::Resuming
                | Self::RollingBack
        )
    }
}

/// Release quarantined after failing its health gate and triggering auto-rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct QuarantinedRelease {
    pub(crate) version: String,
    pub(crate) reason: String,
    pub(crate) at: i64,
}

/// Durable self-update state file readable before SQLite opens (used by both
/// the server and the detached `update-watchdog`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateState {
    pub(crate) phase: UpdatePhase,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) update_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) from_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) to_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) etag: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_checked_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) latest_available: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) release_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) release_notes: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) downloaded_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) total_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) sha256: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bin_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) bin_backup_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) web_dist_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) web_dist_backup_path: Option<PathBuf>,
    #[serde(default)]
    pub(crate) web_dist_updated: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) db_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) db_backup_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) pre_update_user_version: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) resume_snapshot_path: Option<PathBuf>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) expected_port: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) hostname: Option<String>,
    #[serde(default)]
    pub(crate) server_args: Vec<String>,
    #[serde(default)]
    pub(crate) supervised: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) started_ms: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) old_pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) new_pid: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) watchdog_pid: Option<u32>,
    #[serde(default = "default_health_timeout_secs")]
    pub(crate) health_timeout_seconds: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) last_error: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(crate) rollback_reason: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub(crate) quarantined_versions: Vec<QuarantinedRelease>,
}

const fn default_health_timeout_secs() -> u64 {
    60
}

impl UpdateState {
    pub(crate) fn is_quarantined(&self, version: &str) -> bool {
        let needle = version.trim().trim_start_matches('v');
        self.quarantined_versions
            .iter()
            .any(|item| item.version.trim().trim_start_matches('v') == needle)
    }

    pub(crate) fn quarantine(&mut self, version: &str, reason: String, at: i64) {
        let clean = version.trim().trim_start_matches('v').to_owned();
        if let Some(existing) = self
            .quarantined_versions
            .iter_mut()
            .find(|item| item.version == clean)
        {
            existing.reason = reason;
            existing.at = at;
            return;
        }
        self.quarantined_versions.push(QuarantinedRelease {
            version: clean,
            reason,
            at,
        });
    }

    pub(crate) fn unquarantine(&mut self, version: &str) -> bool {
        let clean = version.trim().trim_start_matches('v');
        let before = self.quarantined_versions.len();
        self.quarantined_versions
            .retain(|item| item.version != clean);
        self.quarantined_versions.len() != before
    }

    pub(crate) fn args_os(&self) -> Vec<OsString> {
        self.server_args.iter().map(OsString::from).collect()
    }
}

/// Complete verbatim snapshot persisted right before a self-update restart.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UpdateResumeSnapshot {
    pub(crate) update_id: String,
    pub(crate) from_version: String,
    pub(crate) to_version: String,
    pub(crate) captured_at: i64,
    pub(crate) runtime: RuntimeUpdateSnapshot,
    #[serde(default)]
    pub(crate) permissions: Vec<PendingPermissionSnapshot>,
}

pub(crate) fn state_path(data_dir: &Path) -> PathBuf {
    data_dir.join("update-state.json")
}

pub(crate) fn updates_dir(data_dir: &Path) -> PathBuf {
    data_dir.join("updates")
}

pub(crate) fn resume_snapshot_path(data_dir: &Path, update_id: &str) -> PathBuf {
    updates_dir(data_dir).join(format!("resume-{update_id}.json"))
}

pub(crate) fn load_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Option<T>> {
    if !path.exists() {
        return Ok(None);
    }
    let bytes = fs::read(path).with_context(|| format!("read {}", path.display()))?;
    let parsed =
        serde_json::from_slice(&bytes).with_context(|| format!("parse {}", path.display()))?;
    Ok(Some(parsed))
}

pub(crate) fn save_json<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).with_context(|| format!("create {}", parent.display()))?;
    }
    let tmp = path.with_extension(format!(
        "json.tmp-{}-{}",
        std::process::id(),
        escape_types::now_millis()
    ));
    let encoded = serde_json::to_vec_pretty(value).context("serialize update state")?;
    {
        let mut file = File::create(&tmp).with_context(|| format!("create {}", tmp.display()))?;
        file.write_all(&encoded)
            .with_context(|| format!("write {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("sync {}", tmp.display()))?;
    }
    fs::rename(&tmp, path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), path.display()))?;
    Ok(())
}

pub(crate) fn load_state(data_dir: &Path) -> UpdateState {
    load_json(&state_path(data_dir))
        .ok()
        .flatten()
        .unwrap_or_default()
}
