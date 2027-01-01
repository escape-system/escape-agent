mod channel;
mod proxy;
mod storage;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::{Mutex, RwLock};

use super::archive::{MAX_ARCHIVE_TOTAL_BYTES, extract_archive};
use super::discovery::{RuntimeDiscovery, RuntimeVersion};
use super::error::{AcpError, Result};
use channel::parse_test_manifest;
pub use channel::{
    ReleaseAsset, available_disk_bytes, cli_target, host_is_musl, parse_acp_registry_asset,
    parse_cli_manifest, registry_target,
};
use storage::{
    InstalledReleaseRecord, cleanup_old_releases, find_executable, read_active_managed,
    validate_installed_executable, verify_asset_digest, write_active_record, write_install_record,
};
pub(in crate::acp) use storage::{lock_tree_readonly, unlock_tree_if_exists};

/// Official agent identification reported by `agy acp` during `initialize`.
pub const OFFICIAL_AGENT_NAME: &str = "Antigravity ACP Server";

/// Official Google CLI auto-updater manifest channel base URL.
pub const ANTIGRAVITY_CLI_MANIFEST_BASE: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
/// Environment override for the manifest channel base URL.
pub const ANTIGRAVITY_CLI_MANIFEST_BASE_ENV: &str = "ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE";
/// Official Google Cloud Storage release download URL prefix.
pub const ANTIGRAVITY_CLI_STORAGE_PREFIX: &str =
    "https://storage.googleapis.com/antigravity-public/antigravity-cli/";
/// Environment override rewriting [`ANTIGRAVITY_CLI_STORAGE_PREFIX`] to a mirror base URL.
pub const ANTIGRAVITY_CLI_STORAGE_BASE_ENV: &str = "ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE";
/// Public ACP Registry index used as a fallback distribution channel.
pub const ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// Minimum free disk space required before extracting (~1.25 GiB).
pub const MIN_INSTALL_FREE_BYTES: u64 = 1_250 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
pub(super) const VALIDATE_TIMEOUT: Duration = Duration::from_secs(45);
/// Timeout for the Windows PowerShell disk-free probe.
#[cfg(windows)]
pub(super) const DISK_PROBE_TIMEOUT: Duration = Duration::from_secs(15);
const ACTIVE_FILE: &str = "active.json";
const DOWNLOAD_MAX_ATTEMPTS: usize = 3;
const RETRY_BACKOFF_MS: [u64; 2] = [300, 1000];
const PROGRESS_MIN_DELTA_BYTES: u64 = 256 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(100);
#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Lifecycle phase of managed runtime installation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallPhase {
    /// No install running and no managed runtime installed.
    Idle,
    /// Resolving manifest / checking disk space.
    Checking,
    /// Streaming release archive download.
    Downloading,
    /// Verifying digest and extracting safely.
    Extracting,
    /// Running `--version` + ACP `initialize` handshake verification.
    Validating,
    /// Managed runtime verified and active.
    Installed,
    /// Last install attempt failed.
    Failed,
}

/// Public snapshot returned by [`AntigravityInstaller::state`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallState {
    /// Current install phase.
    pub phase: InstallPhase,
    /// Whether this host OS/architecture supports Google's official Antigravity CLI.
    pub supported: bool,
    /// Version currently active in the managed directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_version: Option<String>,
    /// Path to active managed binary on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub active_path: Option<PathBuf>,
    /// Latest channel version seen by an explicit check.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// Bytes downloaded in the current or last install attempt.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_downloaded: Option<u64>,
    /// Expected total bytes when Content-Length was known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    /// Error summary when `phase == InstallPhase::Failed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Configuration for [`AntigravityInstaller`].
#[derive(Debug, Clone)]
pub struct InstallerConfig {
    /// Root managed runtime folder (e.g. `<data_dir>/antigravity/runtime`).
    pub managed_dir: PathBuf,
    /// Optional manifest channel base override (used by offline tests).
    pub manifest_base_url: String,
    /// ACP Registry index URL used as fallback when the manifest channel fails.
    pub registry_url: String,
    /// Minimum free bytes enforced before download/extract.
    pub min_free_bytes: u64,
    /// Extra environment injected into spawned validation probes.
    pub extra_env: BTreeMap<String, String>,
    /// Skip URL domain restriction for verified test assets (`install_custom_asset`).
    pub skip_official_url_check: bool,
}

impl InstallerConfig {
    /// Creates standard production configuration under `managed_dir`.
    #[must_use]
    pub fn new(managed_dir: PathBuf) -> Self {
        Self {
            managed_dir,
            manifest_base_url: ANTIGRAVITY_CLI_MANIFEST_BASE.to_owned(),
            registry_url: ACP_REGISTRY_URL.to_owned(),
            min_free_bytes: MIN_INSTALL_FREE_BYTES,
            extra_env: BTreeMap::new(),
            skip_official_url_check: false,
        }
    }
}

/// Explicit manager for the user-installed managed `agy` runtime.
#[derive(Debug, Clone)]
pub struct AntigravityInstaller {
    config: InstallerConfig,
    http: reqwest::Client,
    install_lock: Arc<Mutex<()>>,
    state: Arc<RwLock<InstallState>>,
}
