//! Explicit user-triggered managed installation for the official `agy` CLI.
//!
//! Nothing in `escape-antigravity` downloads or removes executables implicitly on
//! startup. Install, update check, and uninstall only run when called
//! explicitly by CLI commands or HTTP routes.
//!
//! Network behavior of the installer client:
//!
//! - **Proxies**: environment `HTTP_PROXY`/`http_proxy`, `HTTPS_PROXY`/`https_proxy`,
//!   `ALL_PROXY`/`all_proxy`, and `NO_PROXY`/`no_proxy` are merged with (on Windows)
//!   the `WinINET` registry values (`ProxyEnable`, `ProxyServer`, `ProxyOverride`),
//!   with environment variables winning per scheme. Loopback hosts are never proxied.
//! - **TLS roots**: the workspace `reqwest` build trusts OS native roots; if
//!   `SSL_CERT_FILE` points at a PEM bundle its certificates are added as extra roots
//!   (useful for corporate TLS interception or custom mirrors).
//! - **Retries**: manifest and registry JSON fetches plus artifact downloads retry up
//!   to 3 attempts on connect/send/stream errors and HTTP 408/429/5xx with a short
//!   backoff (300 ms, 1 s). Every attempt truncates/recreates the temporary file.
//! - **Errors**: reqwest errors surface the full `std::error::Error::source` chain,
//!   the URL, and a platform troubleshooting hint, and are logged at warn level.
//! - **Mirrors**: `ESCAPE_ANTIGRAVITY_CLI_MANIFEST_BASE` overrides the manifest base
//!   URL; `ESCAPE_ANTIGRAVITY_CLI_STORAGE_BASE` rewrites the official Google Cloud
//!   Storage release prefix after the manifest URL has been validated against the
//!   official prefix (`SHA-512`/`SHA-256` verification stays mandatory).
//! - **Fallback**: [`AntigravityInstaller::install_from_manifest`] tries the official
//!   manifest first and then the ACP Registry (`antigravity-acp` id, with legacy
//!   `antigravity` accepted). If downloading the manifest asset fails and the registry
//!   points at a distinct asset, that registry asset is attempted.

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
    InstalledReleaseRecord, cleanup_old_releases, find_executable, lock_tree_readonly,
    read_active_managed, unlock_tree_if_exists, validate_installed_executable, verify_asset_digest,
    write_active_record, write_install_record,
};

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
        let http = build_installer_http_client();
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
        let base = resolve_manifest_base(
            &self.config.manifest_base_url,
            std::env::var(ANTIGRAVITY_CLI_MANIFEST_BASE_ENV)
                .ok()
                .as_deref(),
        );
        let url = format!("{}/{target}.json", base.trim_end_matches('/'));
        let val = self.fetch_json_with_retry(&url, "manifest").await?;

        let asset = if self.config.skip_official_url_check {
            parse_test_manifest(&val)
        } else {
            parse_cli_manifest(&val, std::env::consts::OS, std::env::consts::ARCH, musl)
        }
        .ok_or_else(|| {
            AcpError::Protocol(format!("untrusted or malformed CLI manifest from {url}"))
        })?;
        // Manifest URLs are validated against the official storage prefix before a
        // user-configured mirror rewrites them; digest verification still applies.
        let asset = apply_storage_mirror(
            asset,
            std::env::var(ANTIGRAVITY_CLI_STORAGE_BASE_ENV)
                .ok()
                .as_deref(),
        );

        self.state.write().await.latest_version = Some(asset.version.clone());
        Ok(asset)
    }

    /// Explicitly installs the latest release from the configured manifest channel.
    ///
    /// Tries the official manifest channel first and falls back to the ACP Registry
    /// when the manifest fetch/parse fails or when installing the manifest asset
    /// fails and the registry points at a distinct asset.
    pub async fn install_from_manifest(&self) -> Result<InstallState> {
        match self.check_latest_manifest().await {
            Ok(asset) => match self.install_asset(&asset).await {
                Ok(state) => Ok(state),
                Err(manifest_error) => {
                    self.install_via_registry_fallback(Some(&asset), manifest_error)
                        .await
                }
            },
            Err(manifest_error) => {
                self.install_via_registry_fallback(None, manifest_error)
                    .await
            }
        }
    }

    async fn install_via_registry_fallback(
        &self,
        attempted_manifest_asset: Option<&ReleaseAsset>,
        manifest_error: AcpError,
    ) -> Result<InstallState> {
        let registry_asset = match self.fetch_registry_asset().await {
            Ok(asset) => asset,
            Err(registry_error) => {
                let combined = combine_install_errors(&manifest_error, &registry_error);
                self.record_install_error(&combined).await;
                return Err(combined);
            }
        };
        if let Some(previous) = attempted_manifest_asset
            && previous.url == registry_asset.url
            && previous.sha256 == registry_asset.sha256
            && previous.sha512 == registry_asset.sha512
        {
            // The registry points at the exact asset that just failed; report the
            // original manifest-path error without re-downloading the same bytes.
            return Err(manifest_error);
        }
        match self.install_asset(&registry_asset).await {
            Ok(state) => Ok(state),
            Err(registry_error) => {
                let combined = combine_install_errors(&manifest_error, &registry_error);
                self.record_install_error(&combined).await;
                Err(combined)
            }
        }
    }

    async fn fetch_registry_asset(&self) -> Result<ReleaseAsset> {
        let musl = host_is_musl();
        let target = registry_target(std::env::consts::OS, std::env::consts::ARCH, musl)
            .ok_or_else(|| {
                AcpError::RuntimeNotFound(format!(
                    "unsupported platform {}/{}",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ))
            })?;
        let url = self.config.registry_url.clone();
        let val = self
            .fetch_json_with_retry(&url, "ACP Registry index")
            .await?;
        let asset = parse_acp_registry_asset(&val, &target).ok_or_else(|| {
            AcpError::Protocol(format!(
                "ACP Registry has no verified Antigravity binary for target '{target}' (from {url})"
            ))
        })?;
        let asset = apply_storage_mirror(
            asset,
            std::env::var(ANTIGRAVITY_CLI_STORAGE_BASE_ENV)
                .ok()
                .as_deref(),
        );
        self.state.write().await.latest_version = Some(asset.version.clone());
        Ok(asset)
    }

    async fn record_install_error(&self, error: &AcpError) {
        let mut st = self.state.write().await;
        st.phase = InstallPhase::Failed;
        st.error = Some(error.to_string());
    }

    async fn fetch_json_with_retry(&self, url: &str, label: &str) -> Result<serde_json::Value> {
        let mut attempt = 0;
        loop {
            match self.fetch_json_once(url, label).await {
                Ok(value) => return Ok(value),
                Err(AttemptError::Fatal(error)) => return Err(error),
                Err(AttemptError::Retryable(error)) => {
                    let Some(delay) = retry_backoff_after_failure(attempt) else {
                        return Err(error);
                    };
                    tracing::warn!(
                        url,
                        attempt = attempt + 1,
                        error = %error,
                        "Antigravity {label} request failed; retrying"
                    );
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn fetch_json_once(
        &self,
        url: &str,
        label: &str,
    ) -> std::result::Result<serde_json::Value, AttemptError> {
        let action = format!("failed to fetch {label}");
        let resp = self.http.get(url).send().await.map_err(|error| {
            AttemptError::Retryable(request_transport_error(&action, url, &error))
        })?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(AttemptError::Fatal(AcpError::Transport(format!(
                "{label} HTTP error for {url}: unexpected HTTP redirect ({status})"
            ))));
        }
        if retryable_http_status(status) {
            return Err(AttemptError::Retryable(AcpError::Transport(format!(
                "{label} HTTP error for {url}: HTTP {status}"
            ))));
        }
        let resp = resp.error_for_status().map_err(|error| {
            AttemptError::Fatal(request_http_error(
                &format!("{label} HTTP error"),
                url,
                &error,
            ))
        })?;
        let bytes = resp.bytes().await.map_err(|error| {
            AttemptError::Retryable(request_transport_error(
                &format!("failed to read {label} response from"),
                url,
                &error,
            ))
        })?;
        serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|error| {
            AttemptError::Fatal(AcpError::Protocol(format!(
                "invalid JSON {label} from {url}: {error}"
            )))
        })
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
        let (exe_abs, exe_rel) =
            extract_release_executable(&archive_path, &extract_dir, asset).await?;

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
            if target_dir.exists() {
                fs::remove_dir_all(&target_dir).map_err(|error| {
                    tree_operation_error(
                        "remove previous Antigravity runtime release",
                        &target_dir,
                        &error,
                    )
                })?;
            }
            // Move before locking `0o555`: on Linux `rename(2)` across parent directories updates
            // `<dir>/..` and fails with EACCES for non-root users if the directory is read-only.
            fs::rename(&extract_dir, &target_dir).map_err(|error| {
                tree_operation_error(
                    "move new Antigravity runtime release into place",
                    &target_dir,
                    &error,
                )
            })?;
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
    ///
    /// Removal failures (for example a running `agy.exe` locking its release files
    /// on Windows) are reported with an actionable error instead of being masked;
    /// the active record is only removed once the releases directory is gone, and
    /// state is left `Failed` with the error when managed files remain on disk.
    pub async fn uninstall(&self) -> Result<InstallState> {
        let _guard = self.install_lock.lock().await;
        let releases_dir = self.config.managed_dir.join("releases");
        unlock_tree_if_exists(&releases_dir);
        if releases_dir.exists()
            && let Err(error) = fs::remove_dir_all(&releases_dir)
            && releases_dir.exists()
        {
            let message = format_tree_operation_error(
                "remove managed Antigravity runtime files",
                &releases_dir,
                &error,
                cfg!(windows),
            );
            tracing::warn!(path = %releases_dir.display(), %error, "Antigravity uninstall could not remove release files");
            let active = read_active_managed(&self.config.managed_dir);
            let mut st = self.state.write().await;
            st.phase = InstallPhase::Failed;
            st.active_version = active.as_ref().map(|a| a.1.clone());
            st.active_path = active.map(|a| a.0);
            st.error = Some(message.clone());
            return Err(AcpError::Io(io::Error::new(error.kind(), message)));
        }
        let active_path = self.config.managed_dir.join(ACTIVE_FILE);
        if active_path.exists()
            && let Err(error) = fs::remove_file(&active_path)
            && active_path.exists()
        {
            let message = format_tree_operation_error(
                "remove managed Antigravity active release record",
                &active_path,
                &error,
                cfg!(windows),
            );
            tracing::warn!(path = %active_path.display(), %error, "Antigravity uninstall could not remove active record");
            let mut st = self.state.write().await;
            st.phase = InstallPhase::Failed;
            st.active_version = None;
            st.active_path = None;
            st.error = Some(message.clone());
            return Err(AcpError::Io(io::Error::new(error.kind(), message)));
        }
        if releases_dir.exists() || active_path.exists() {
            let message = format!(
                "Antigravity runtime files remain after uninstall in {}",
                self.config.managed_dir.display()
            );
            tracing::warn!(path = %self.config.managed_dir.display(), "Antigravity uninstall left managed files on disk");
            let mut st = self.state.write().await;
            st.phase = InstallPhase::Failed;
            st.error = Some(message.clone());
            return Err(AcpError::Protocol(message));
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
        let mut attempt = 0;
        loop {
            match self.download_to_file_once(url, dest).await {
                Ok(()) => return Ok(()),
                Err(AttemptError::Fatal(error)) => {
                    let _ = tokio::fs::remove_file(dest).await;
                    return Err(error);
                }
                Err(AttemptError::Retryable(error)) => {
                    let _ = tokio::fs::remove_file(dest).await;
                    let Some(delay) = retry_backoff_after_failure(attempt) else {
                        return Err(error);
                    };
                    tracing::warn!(
                        url,
                        attempt = attempt + 1,
                        error = %error,
                        "Antigravity artifact download failed; retrying"
                    );
                    self.update_phase(InstallPhase::Downloading, Some(0), None)
                        .await;
                    tokio::time::sleep(delay).await;
                    attempt += 1;
                }
            }
        }
    }

    async fn download_to_file_once(
        &self,
        url: &str,
        dest: &Path,
    ) -> std::result::Result<(), AttemptError> {
        let resp = self.http.get(url).send().await.map_err(|error| {
            AttemptError::Retryable(request_transport_error("failed to download", url, &error))
        })?;
        let status = resp.status();
        if status.is_redirection() {
            return Err(AttemptError::Fatal(AcpError::Transport(format!(
                "download HTTP error for {url}: unexpected HTTP redirect ({status})"
            ))));
        }
        if retryable_http_status(status) {
            return Err(AttemptError::Retryable(AcpError::Transport(format!(
                "download HTTP error for {url}: HTTP {status}"
            ))));
        }
        let mut resp = resp.error_for_status().map_err(|error| {
            AttemptError::Fatal(request_http_error("download HTTP error", url, &error))
        })?;

        let total = resp.content_length();
        if let Some(len) = total
            && len > MAX_ARCHIVE_TOTAL_BYTES
        {
            return Err(AttemptError::Fatal(AcpError::Protocol(format!(
                "download content-length {len} exceeds {MAX_ARCHIVE_TOTAL_BYTES} bytes"
            ))));
        }
        self.update_phase(InstallPhase::Downloading, Some(0), total)
            .await;

        // Fresh/truncated temp file for every attempt so a failed stream never leaves
        // stale bytes that could be mistaken for a complete download.
        let mut file = tokio::fs::File::create(dest)
            .await
            .map_err(|error| AttemptError::Fatal(AcpError::Io(error)))?;
        let mut downloaded: u64 = 0;
        let mut last_reported: u64 = 0;
        let mut last_report_at = tokio::time::Instant::now();
        loop {
            match resp.chunk().await {
                Ok(Some(chunk)) => {
                    downloaded = downloaded
                        .checked_add(chunk.len() as u64)
                        .filter(|d| *d <= MAX_ARCHIVE_TOTAL_BYTES)
                        .ok_or_else(|| {
                            AttemptError::Fatal(AcpError::Protocol(format!(
                                "download exceeded {MAX_ARCHIVE_TOTAL_BYTES} byte limit"
                            )))
                        })?;
                    file.write_all(&chunk)
                        .await
                        .map_err(|error| AttemptError::Fatal(AcpError::Io(error)))?;
                    if downloaded.saturating_sub(last_reported) >= PROGRESS_MIN_DELTA_BYTES
                        || last_report_at.elapsed() >= PROGRESS_MIN_INTERVAL
                    {
                        self.state.write().await.bytes_downloaded = Some(downloaded);
                        last_reported = downloaded;
                        last_report_at = tokio::time::Instant::now();
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    return Err(AttemptError::Retryable(request_transport_error(
                        "stream read error from",
                        url,
                        &error,
                    )));
                }
            }
        }
        if downloaded != last_reported {
            self.state.write().await.bytes_downloaded = Some(downloaded);
        }
        if let Some(expected) = total
            && downloaded != expected
        {
            return Err(AttemptError::Retryable(AcpError::Transport(format!(
                "download truncated for {url}: expected {expected} bytes, received {downloaded}"
            ))));
        }
        file.flush()
            .await
            .map_err(|error| AttemptError::Fatal(AcpError::Io(error)))?;
        Ok(())
    }
}

async fn extract_release_executable(
    archive_path: &Path,
    extract_dir: &Path,
    asset: &ReleaseAsset,
) -> Result<(PathBuf, PathBuf)> {
    let extract_archive_path = archive_path.to_path_buf();
    let extract_dir_clone = extract_dir.to_path_buf();
    let extract_format = asset.format;
    let extract_exe_name = asset.executable_name.clone();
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
    .map_err(|e| AcpError::Protocol(format!("extract task failed: {e}")))?
}

enum AttemptError {
    Retryable(AcpError),
    Fatal(AcpError),
}

/// Retry delay after a failed attempt (`0` -> 300 ms, `1` -> 1 s, then give up
/// once [`DOWNLOAD_MAX_ATTEMPTS`] attempts have been made).
fn retry_backoff_after_failure(failed_attempt: usize) -> Option<Duration> {
    if failed_attempt + 1 >= DOWNLOAD_MAX_ATTEMPTS {
        return None;
    }
    RETRY_BACKOFF_MS
        .get(failed_attempt)
        .map(|ms| Duration::from_millis(*ms))
}

/// HTTP statuses that are safe to retry (timeouts, throttling, transient server errors).
fn retryable_http_status(status: reqwest::StatusCode) -> bool {
    matches!(status.as_u16(), 408 | 429 | 500..=599)
}

/// Flattens an error and its full `source()` chain into one readable message.
fn format_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut current: Option<&(dyn std::error::Error + 'static)> = Some(error);
    while let Some(err) = current {
        let text = err.to_string();
        if !text.is_empty() && !parts.iter().any(|part| part == &text) {
            parts.push(text);
        }
        current = err.source();
    }
    parts.join(": ")
}

fn transport_troubleshooting_hint(windows: bool) -> &'static str {
    if windows {
        " (Windows: check network connectivity, WinINET/HTTPS_PROXY proxy settings, corporate TLS \
         interception, and SSL_CERT_FILE root certificates)"
    } else {
        " (check network connectivity, proxy settings, and TLS root certificates)"
    }
}

fn format_transport_error(
    action: &str,
    url: &str,
    error: &(dyn std::error::Error + 'static),
    windows: bool,
) -> String {
    format!(
        "{action} {url}: {}{}",
        format_error_chain(error),
        transport_troubleshooting_hint(windows)
    )
}

fn request_transport_error(action: &str, url: &str, error: &reqwest::Error) -> AcpError {
    let message = format_transport_error(action, url, error, cfg!(windows));
    tracing::warn!(
        url,
        action,
        detail = %message,
        "Antigravity installer transport error"
    );
    AcpError::Transport(message)
}

fn request_http_error(context: &str, url: &str, error: &reqwest::Error) -> AcpError {
    let message = format!("{context} for {url}: {}", format_error_chain(error));
    tracing::warn!(
        url,
        context,
        detail = %message,
        "Antigravity installer HTTP error"
    );
    AcpError::Transport(message)
}

fn format_tree_operation_error(
    action: &str,
    path: &Path,
    error: &io::Error,
    windows: bool,
) -> String {
    let base = format!("failed to {action} {}: {error}", path.display());
    if windows {
        format!(
            "{base}; close any running Antigravity/agy process that is using the previous \
             release, then retry"
        )
    } else {
        base
    }
}

fn tree_operation_error(action: &str, path: &Path, error: &io::Error) -> AcpError {
    let message = format_tree_operation_error(action, path, error, cfg!(windows));
    tracing::warn!(
        path = %path.display(),
        %error,
        action,
        "Antigravity managed runtime filesystem operation failed"
    );
    AcpError::Io(io::Error::new(error.kind(), message))
}

fn combine_install_errors(manifest_error: &AcpError, registry_error: &AcpError) -> AcpError {
    AcpError::Transport(format!(
        "official Antigravity manifest path failed: {manifest_error}; ACP Registry fallback \
         failed: {registry_error}"
    ))
}

fn resolve_manifest_base(configured: &str, env_override: Option<&str>) -> String {
    env_override
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(configured)
        .to_owned()
}

fn rewrite_storage_url(url: &str, storage_base: &str) -> Option<String> {
    let base = storage_base.trim().trim_end_matches('/');
    if base.is_empty() {
        return None;
    }
    let parsed = url::Url::parse(base).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let rest = url.strip_prefix(ANTIGRAVITY_CLI_STORAGE_PREFIX)?;
    Some(format!("{base}/{rest}"))
}

fn apply_storage_mirror(asset: ReleaseAsset, storage_base: Option<&str>) -> ReleaseAsset {
    let Some(base) = storage_base.map(str::trim).filter(|b| !b.is_empty()) else {
        return asset;
    };
    if let Some(rewritten) = rewrite_storage_url(&asset.url, base) {
        tracing::info!(
            original = %asset.url,
            mirror = %rewritten,
            "rewriting Antigravity CLI download URL to configured storage mirror"
        );
        ReleaseAsset {
            url: rewritten,
            ..asset
        }
    } else {
        if asset.url.starts_with(ANTIGRAVITY_CLI_STORAGE_PREFIX) {
            tracing::warn!(
                storage_base = base,
                url = %asset.url,
                "ignoring invalid Antigravity storage mirror base URL"
            );
        }
        asset
    }
}

fn load_extra_root_certificates(
    path: Option<&Path>,
) -> std::result::Result<Vec<reqwest::Certificate>, String> {
    let Some(path) = path else {
        return Ok(Vec::new());
    };
    let bytes = fs::read(path)
        .map_err(|error| format!("failed to read SSL_CERT_FILE {}: {error}", path.display()))?;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(format!("SSL_CERT_FILE {} is empty", path.display()));
    }
    let certs = reqwest::Certificate::from_pem_bundle(&bytes).map_err(|error| {
        format!(
            "failed to parse PEM certificates from SSL_CERT_FILE {}: {error}",
            path.display()
        )
    })?;
    if certs.is_empty() {
        return Err(format!(
            "SSL_CERT_FILE {} contained no PEM certificates",
            path.display()
        ));
    }
    Ok(certs)
}

fn build_installer_http_client() -> reqwest::Client {
    let plan = proxy::ProxyPlan::from_system();
    for warning in plan.warnings() {
        tracing::warn!("{warning}");
    }
    let plan = Arc::new(plan);
    let mut builder = reqwest::Client::builder()
        .timeout(DOWNLOAD_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .proxy(reqwest::Proxy::custom(move |url| plan.proxy_for_url(url)));
    let cert_path = std::env::var_os("SSL_CERT_FILE")
        .map(PathBuf::from)
        .filter(|path| !path.as_os_str().is_empty());
    match load_extra_root_certificates(cert_path.as_deref()) {
        Ok(certs) => {
            for cert in certs {
                builder = builder.add_root_certificate(cert);
            }
        }
        Err(error) => {
            tracing::warn!(%error, "ignoring SSL_CERT_FILE for Antigravity installer client");
        }
    }
    builder.build().unwrap_or_else(|error| {
        tracing::warn!(
            %error,
            "failed to build Antigravity installer HTTP client; falling back to default client"
        );
        reqwest::Client::new()
    })
}
