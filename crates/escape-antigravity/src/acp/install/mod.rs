//! Explicit user-triggered managed installation for the official `agy` CLI.
//!
//! Nothing in `escape-antigravity` downloads or removes executables implicitly on
//! startup. Install, update check, and uninstall only run when called
//! explicitly by CLI commands or HTTP routes.

mod channel;
mod storage;

#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::fs;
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
    parse_cli_manifest,
};
use storage::{
    InstalledReleaseRecord, cleanup_old_releases, find_executable, lock_tree_readonly,
    read_active_managed, unlock_tree_if_exists, validate_installed_executable, verify_asset_digest,
    write_active_record, write_install_record,
};

/// Official agent identification reported by `agy acp` during `initialize`.
pub const OFFICIAL_AGENT_NAME: &str = "Antigravity ACP Server";

/// Official Google CLI auto-updater manifest channel base URL.
pub const ANTIGRAVITY_CLI_MANIFEST_BASE: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests";
/// Official Google Cloud Storage release download URL prefix.
pub const ANTIGRAVITY_CLI_STORAGE_PREFIX: &str =
    "https://storage.googleapis.com/antigravity-public/antigravity-cli/";
/// Public ACP Registry index used when checking ACP distribution entries.
pub const ACP_REGISTRY_URL: &str =
    "https://cdn.agentclientprotocol.com/registry/v1/latest/registry.json";
/// Minimum free disk space required before extracting (~1.25 GiB).
pub const MIN_INSTALL_FREE_BYTES: u64 = 1_250 * 1024 * 1024;
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
pub(super) const VALIDATE_TIMEOUT: Duration = Duration::from_secs(45);
const ACTIVE_FILE: &str = "active.json";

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

impl AntigravityInstaller {
    /// Builds an installer over `config`, inspecting any existing active release on disk.
    #[must_use]
    pub fn new(config: InstallerConfig) -> Self {
        let supported =
            cli_target(std::env::consts::OS, std::env::consts::ARCH, host_is_musl()).is_some();
        let active = read_active_managed(&config.managed_dir);
        let state = InstallState {
            phase: if active.is_some() {
                InstallPhase::Installed
            } else {
                InstallPhase::Idle
            },
            supported,
            active_version: active.as_ref().map(|a| a.1.clone()),
            active_path: active.map(|a| a.0),
            latest_version: None,
            bytes_downloaded: None,
            bytes_total: None,
            error: None,
        };
        let http = reqwest::Client::builder()
            .timeout(DOWNLOAD_TIMEOUT)
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        Self {
            config,
            http,
            install_lock: Arc::new(Mutex::new(())),
            state: Arc::new(RwLock::new(state)),
        }
    }

    /// Root managed runtime directory.
    #[must_use]
    pub fn managed_dir(&self) -> &Path {
        &self.config.managed_dir
    }

    /// Current install state snapshot.
    pub async fn state(&self) -> InstallState {
        self.state.read().await.clone()
    }

    /// Resolves the active managed binary if intact on disk. Never installs anything.
    #[must_use]
    pub fn resolve_active(&self) -> Option<(PathBuf, RuntimeVersion)> {
        let (path, ver_str) = read_active_managed(&self.config.managed_dir)?;
        let version = RuntimeVersion::parse(&ver_str)?;
        Some((path, version))
    }

    /// Builds a [`RuntimeDiscovery`] configured with any active managed binary.
    #[must_use]
    pub fn discovery(
        &self,
        configured: Option<PathBuf>,
        minimum: Option<RuntimeVersion>,
    ) -> RuntimeDiscovery {
        RuntimeDiscovery {
            configured,
            managed: self.resolve_active().map(|(p, _)| p),
            minimum,
        }
    }

    /// Explicitly queries the configured manifest channel for the latest official CLI asset.
    pub async fn check_latest_manifest(&self) -> Result<ReleaseAsset> {
        let musl = host_is_musl();
        let target =
            cli_target(std::env::consts::OS, std::env::consts::ARCH, musl).ok_or_else(|| {
                AcpError::RuntimeNotFound(format!(
                    "unsupported platform {}/{}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ))
            })?;
        let url = format!(
            "{}/{target}.json",
            self.config.manifest_base_url.trim_end_matches('/')
        );
        let resp = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|e| AcpError::Transport(format!("failed to fetch manifest {url}: {e}")))?;
        let val: serde_json::Value =
            ensure_non_redirect_success(resp, &url, "manifest HTTP error")?
                .json()
                .await
                .map_err(|e| {
                    AcpError::Protocol(format!("invalid JSON manifest from {url}: {e}"))
                })?;

        let asset = if self.config.skip_official_url_check {
            parse_test_manifest(&val)
        } else {
            parse_cli_manifest(&val, std::env::consts::OS, std::env::consts::ARCH, musl)
        }
        .ok_or_else(|| {
            AcpError::Protocol(format!("untrusted or malformed CLI manifest from {url}"))
        })?;

        self.state.write().await.latest_version = Some(asset.version.clone());
        Ok(asset)
    }

    /// Explicitly installs the latest release from the configured manifest channel.
    pub async fn install_from_manifest(&self) -> Result<InstallState> {
        let asset = self.check_latest_manifest().await?;
        self.install_asset(&asset).await
    }

    /// Explicitly downloads, verifies, extracts, validates, and activates `asset`.
    pub async fn install_asset(&self, asset: &ReleaseAsset) -> Result<InstallState> {
        let _guard = self.install_lock.lock().await;
        match self.run_install_asset(asset).await {
            Ok(state) => Ok(state),
            Err(err) => {
                let mut st = self.state.write().await;
                st.phase = InstallPhase::Failed;
                st.error = Some(err.to_string());
                Err(err)
            }
        }
    }

    async fn run_install_asset(&self, asset: &ReleaseAsset) -> Result<InstallState> {
        self.update_phase(InstallPhase::Checking, None, None).await;
        fs::create_dir_all(&self.config.managed_dir)?;
        if let Some(free) = available_disk_bytes(&self.config.managed_dir).await
            && free < self.config.min_free_bytes
        {
            return Err(AcpError::Protocol(format!(
                "insufficient disk space for Antigravity runtime (need {} MiB free, have {} MiB)",
                self.config.min_free_bytes / (1024 * 1024),
                free / (1024 * 1024)
            )));
        }

        let releases_dir = self.config.managed_dir.join("releases");
        fs::create_dir_all(&releases_dir)?;
        let release_id = asset.release_id();
        let target_dir = releases_dir.join(&release_id);
        let staging_dir = releases_dir.join(format!("staging-{release_id}"));
        unlock_tree_if_exists(&staging_dir);
        let _ = fs::remove_dir_all(&staging_dir);
        fs::create_dir_all(&staging_dir)?;

        let archive_path = staging_dir.join("download.artifact");
        self.download_to_file(&asset.url, &archive_path).await?;
        let verify_path = archive_path.clone();
        let verify_asset = asset.clone();
        tokio::task::spawn_blocking(move || verify_asset_digest(&verify_path, &verify_asset))
            .await
            .map_err(|e| AcpError::Protocol(format!("digest task failed: {e}")))??;

        self.update_phase(InstallPhase::Extracting, None, None)
            .await;
        let extract_dir = staging_dir.join("unpacked");
        let extract_archive_path = archive_path.clone();
        let extract_dir_clone = extract_dir.clone();
        let extract_format = asset.format;
        let extract_exe_name = asset.executable_name.clone();
        let (exe_abs, exe_rel) =
            tokio::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf)> {
                let extracted = extract_archive(
                    &extract_archive_path,
                    &extract_dir_clone,
                    extract_format,
                    &extract_exe_name,
                )?;
                let _ = fs::remove_file(&extract_archive_path);
                let exe_abs = find_executable(&extracted, &extract_exe_name)?;
                super::archive::set_executable_mode(&exe_abs, true)?;
                let exe_rel = exe_abs
                    .strip_prefix(&extract_dir_clone)
                    .map_err(|e| AcpError::Protocol(e.to_string()))?
                    .to_path_buf();
                Ok((exe_abs, exe_rel))
            })
            .await
            .map_err(|e| AcpError::Protocol(format!("extract task failed: {e}")))??;

        self.update_phase(InstallPhase::Validating, None, None)
            .await;
        validate_installed_executable(
            &exe_abs,
            &asset.version,
            &staging_dir,
            &self.config.extra_env,
        )
        .await?;

        let managed_dir = self.config.managed_dir.clone();
        let version = asset.version.clone();
        let active_exe = tokio::task::spawn_blocking(move || -> Result<PathBuf> {
            write_install_record(
                &extract_dir,
                &InstalledReleaseRecord {
                    release_id: release_id.clone(),
                    version,
                    executable_rel: exe_rel.to_string_lossy().into_owned(),
                },
            )?;

            unlock_tree_if_exists(&target_dir);
            let _ = fs::remove_dir_all(&target_dir);
            // Move before locking `0o555`: on Linux `rename(2)` across parent directories updates
            // `<dir>/..` and fails with EACCES for non-root users if the directory is read-only.
            fs::rename(&extract_dir, &target_dir)?;
            let _ = fs::remove_dir_all(&staging_dir);
            lock_tree_readonly(&target_dir)?;

            let active_exe = target_dir.join(&exe_rel);
            write_active_record(&managed_dir, &release_id)?;
            cleanup_old_releases(&releases_dir, &release_id);
            Ok(active_exe)
        })
        .await
        .map_err(|e| AcpError::Protocol(format!("install commit task failed: {e}")))??;

        let mut st = self.state.write().await;
        st.phase = InstallPhase::Installed;
        st.active_version = Some(asset.version.clone());
        st.active_path = Some(active_exe);
        st.latest_version = Some(asset.version.clone());
        st.error = None;
        Ok(st.clone())
    }

    /// Explicitly removes all managed Antigravity CLI versions installed by this manager.
    pub async fn uninstall(&self) -> Result<InstallState> {
        let _guard = self.install_lock.lock().await;
        let active_path = self.config.managed_dir.join(ACTIVE_FILE);
        if active_path.exists() {
            let _ = fs::remove_file(&active_path);
        }
        let releases_dir = self.config.managed_dir.join("releases");
        unlock_tree_if_exists(&releases_dir);
        if releases_dir.exists() {
            fs::remove_dir_all(&releases_dir)?;
        }
        let mut st = self.state.write().await;
        st.phase = InstallPhase::Idle;
        st.active_version = None;
        st.active_path = None;
        st.bytes_downloaded = None;
        st.bytes_total = None;
        st.error = None;
        Ok(st.clone())
    }

    async fn update_phase(&self, phase: InstallPhase, down: Option<u64>, total: Option<u64>) {
        let mut st = self.state.write().await;
        st.phase = phase;
        if let Some(d) = down {
            st.bytes_downloaded = Some(d);
        }
        if total.is_some() {
            st.bytes_total = total;
        }
        st.error = None;
    }

    async fn download_to_file(&self, url: &str, dest: &Path) -> Result<()> {
        let resp = self
            .http
            .get(url)
            .send()
            .await
            .map_err(|e| AcpError::Transport(format!("failed to download {url}: {e}")))?;
        let mut resp = ensure_non_redirect_success(resp, url, "download HTTP error")?;

        let total = resp.content_length();
        if let Some(len) = total
            && len > MAX_ARCHIVE_TOTAL_BYTES
        {
            return Err(AcpError::Protocol(format!(
                "download content-length {len} exceeds {MAX_ARCHIVE_TOTAL_BYTES} bytes"
            )));
        }
        self.update_phase(InstallPhase::Downloading, Some(0), total)
            .await;

        let mut file = tokio::fs::File::create(dest).await?;
        let mut downloaded: u64 = 0;
        while let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| AcpError::Transport(format!("stream read error: {e}")))?
        {
            downloaded = downloaded
                .checked_add(chunk.len() as u64)
                .filter(|d| *d <= MAX_ARCHIVE_TOTAL_BYTES)
                .ok_or_else(|| {
                    AcpError::Protocol(format!(
                        "download exceeded {MAX_ARCHIVE_TOTAL_BYTES} byte limit"
                    ))
                })?;
            file.write_all(&chunk).await?;
            self.state.write().await.bytes_downloaded = Some(downloaded);
        }
        file.flush().await?;
        Ok(())
    }
}

fn ensure_non_redirect_success(
    resp: reqwest::Response,
    url: &str,
    context: &str,
) -> Result<reqwest::Response> {
    if resp.status().is_redirection() {
        return Err(AcpError::Transport(format!(
            "{context} for {url}: unexpected HTTP redirect ({})",
            resp.status()
        )));
    }
    resp.error_for_status()
        .map_err(|e| AcpError::Transport(format!("{context} for {url}: {e}")))
}
