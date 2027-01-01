use std::ffi::OsStr;
use std::fs::{self, File};
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use reqwest::redirect::Policy;
use reqwest::{Client, Response, StatusCode};
use serde_json::Value;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;
use url::Url;

use crate::ToolError;
use crate::archive::{ArchiveFormat, ExpectedDigest, extract_archive, set_executable_mode};

use super::{RIPWIRE_INSTALL_CMD, find_ripwire_binary, is_allowed_ripwire_env_for};

/// Set to `0`, `false`, `no`, or `off` to disable automatic `ripwire` installation.
pub const RIPWIRE_AUTO_INSTALL_ENV: &str = "ESCAPE_RIPWIRE_AUTO_INSTALL";
/// Optional mirror or local-test base URL overriding GitHub release endpoints.
pub const RIPWIRE_RELEASE_BASE_ENV: &str = "ESCAPE_RIPWIRE_RELEASE_BASE_URL";
/// Pinned fallback release tag used when `releases/latest` is unreachable or rate-limited.
pub const RIPWIRE_PINNED_VERSION: &str = "v0.7.2";
/// Upstream GitHub repository owning `ripwire` releases.
pub const RIPWIRE_GITHUB_REPO: &str = "redhat-et/ripwire";
/// Maximum permitted compressed release archive size (128 MiB).
pub const MAX_RIPWIRE_ARCHIVE_BYTES: u64 = 128 * 1024 * 1024;

const DEFAULT_LATEST_API_URL: &str =
    "https://api.github.com/repos/redhat-et/ripwire/releases/latest";
const DEFAULT_DOWNLOAD_BASE_URL: &str = "https://github.com/redhat-et/ripwire/releases/download";
const ALLOWED_GITHUB_HOSTS: &[&str] = &[
    "api.github.com",
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];
const MAX_SIDECAR_BYTES: usize = 4 * 1024;
const MAX_DOWNLOAD_RETRIES: u32 = 4;
const MAX_RANGE_RESETS: u32 = 2;
const RETRY_BASE_DELAY: Duration = Duration::from_millis(150);
const RETRY_MAX_DELAY: Duration = Duration::from_secs(2);
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const USER_AGENT: &str = concat!("escape-agent/", env!("CARGO_PKG_VERSION"));

static INSTALL_LOCK: Mutex<()> = Mutex::const_new(());

/// Structured failure returned by automatic `ripwire` discovery/installation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct RipwireInstallError {
    pub code: &'static str,
    pub message: String,
    pub install_command: &'static str,
}

impl RipwireInstallError {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            install_command: RIPWIRE_INSTALL_CMD,
        }
    }

    pub(crate) fn disabled() -> Self {
        Self::new(
            "auto_install_disabled",
            format!(
                "`ripwire` binary was not found and automatic installation is disabled \
                 ({RIPWIRE_AUTO_INSTALL_ENV}=0). Install it manually with: `{RIPWIRE_INSTALL_CMD}`"
            ),
        )
    }

    fn cancelled() -> Self {
        Self::new("cancelled", "ripwire installation cancelled")
    }

    /// Converts this error into a [`ToolError`] carrying install guidance metadata.
    #[must_use]
    pub fn to_tool_error(&self, operation: &str) -> ToolError {
        ToolError::new(self.message.clone()).with_metadata(serde_json::json!({
            "operation": operation,
            "engine": "ripwire",
            "ripwire_install_error": self.code,
            "ripwire_install_command": self.install_command,
        }))
    }
}

/// Whether automatic `ripwire` installation is enabled (defaults to `true`).
#[must_use]
pub fn auto_install_enabled() -> bool {
    let raw = std::env::var_os(RIPWIRE_AUTO_INSTALL_ENV);
    auto_install_enabled_for(raw.as_deref())
}

pub(super) fn auto_install_enabled_for(raw: Option<&OsStr>) -> bool {
    let Some(val) = raw.and_then(OsStr::to_str) else {
        return true;
    };
    !matches!(
        val.trim().to_ascii_lowercase().as_str(),
        "0" | "false" | "no" | "off"
    )
}

/// Managed binary path `<data_dir>/bin/ripwire` (`.exe` on Windows).
///
/// `<data_dir>` follows `docs/35-windows-compatibility.md` precedence:
/// `ESCAPE_DATA_DIR` -> `XDG_DATA_HOME/escape-agent` -> `HOME/.local/share/escape-agent`
/// -> (Windows) `LOCALAPPDATA/escape-agent` -> (Windows) `USERPROFILE/.local/share/escape-agent`
/// -> `<temp>/escape-agent`.
#[must_use]
pub fn managed_ripwire_path() -> PathBuf {
    let escape_data = std::env::var_os("ESCAPE_DATA_DIR");
    let xdg_data = std::env::var_os("XDG_DATA_HOME");
    let home = std::env::var_os("HOME");
    let local_appdata = if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA")
    } else {
        None
    };
    let userprofile = if cfg!(windows) {
        std::env::var_os("USERPROFILE")
    } else {
        None
    };
    resolve_managed_ripwire_path_for(
        escape_data.as_deref(),
        xdg_data.as_deref(),
        home.as_deref(),
        local_appdata.as_deref(),
        userprofile.as_deref(),
        &std::env::temp_dir(),
        cfg!(windows),
    )
}

pub(super) fn resolve_managed_ripwire_path_for(
    escape_data_dir: Option<&OsStr>,
    xdg_data_home: Option<&OsStr>,
    home: Option<&OsStr>,
    local_appdata: Option<&OsStr>,
    userprofile: Option<&OsStr>,
    temp_dir: &Path,
    windows: bool,
) -> PathBuf {
    let data_dir = if let Some(dir) = non_empty(escape_data_dir) {
        PathBuf::from(dir)
    } else if let Some(dir) = non_empty(xdg_data_home) {
        PathBuf::from(dir).join("escape-agent")
    } else if let Some(dir) = non_empty(home) {
        PathBuf::from(dir)
            .join(".local")
            .join("share")
            .join("escape-agent")
    } else if windows && let Some(dir) = non_empty(local_appdata) {
        PathBuf::from(dir).join("escape-agent")
    } else if windows && let Some(dir) = non_empty(userprofile) {
        PathBuf::from(dir)
            .join(".local")
            .join("share")
            .join("escape-agent")
    } else {
        temp_dir.join("escape-agent")
    };
    data_dir.join("bin").join(ripwire_exe_name(windows))
}

fn non_empty(val: Option<&OsStr>) -> Option<&OsStr> {
    val.filter(|s| !s.is_empty())
}

const fn ripwire_exe_name(windows: bool) -> &'static str {
    if windows { "ripwire.exe" } else { "ripwire" }
}

/// Maps `(std::env::consts::OS, std::env::consts::ARCH)` to the upstream release asset name.
pub(super) fn ripwire_asset_for(
    os: &str,
    arch: &str,
    version_tag: &str,
) -> Result<(String, ArchiveFormat), RipwireInstallError> {
    let ver = version_tag.trim().trim_start_matches('v');
    match (os, arch) {
        ("linux", "x86_64") => Ok((
            format!("ripwire-{ver}-linux-x64.tar.gz"),
            ArchiveFormat::TarGz,
        )),
        ("linux", "aarch64") => Ok((
            format!("ripwire-{ver}-linux-arm64.tar.gz"),
            ArchiveFormat::TarGz,
        )),
        ("macos", "aarch64") => Ok((
            format!("ripwire-{ver}-macos-arm64.tar.gz"),
            ArchiveFormat::TarGz,
        )),
        ("windows", "x86_64") => Ok((format!("ripwire-{ver}-windows-x64.zip"), ArchiveFormat::Zip)),
        other => Err(RipwireInstallError::new(
            "unsupported_platform",
            format!(
                "No prebuilt `ripwire` {RIPWIRE_PINNED_VERSION} release asset is published for \
                 {}/{}. Older platforms (such as Intel macOS) may use release v0.6.1 or build \
                 from source at https://github.com/{RIPWIRE_GITHUB_REPO}.",
                other.0, other.1
            ),
        )),
    }
}

/// Ensures `ripwire` is available, downloading and verifying it into
/// [`managed_ripwire_path`] on first use when auto-install is enabled.
///
/// Concurrent callers serialize through a single-flight lock so only one
/// download occurs.
pub async fn ensure_ripwire_installed(
    cancel: Option<&CancellationToken>,
) -> Result<PathBuf, RipwireInstallError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RipwireInstallError::cancelled());
    }
    if let Some(existing) = find_ripwire_binary() {
        return Ok(existing);
    }
    if !auto_install_enabled() {
        return Err(RipwireInstallError::disabled());
    }

    let _guard = if let Some(tok) = cancel {
        tokio::select! {
            () = tok.cancelled() => return Err(RipwireInstallError::cancelled()),
            guard = INSTALL_LOCK.lock() => guard,
        }
    } else {
        INSTALL_LOCK.lock().await
    };

    // Re-check after acquiring the single-flight lock so queued callers reuse the install.
    if let Some(existing) = find_ripwire_binary() {
        return Ok(existing);
    }
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RipwireInstallError::cancelled());
    }

    let dest_path = managed_ripwire_path();
    let base_override = std::env::var(RIPWIRE_RELEASE_BASE_ENV)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    match base_override {
        Some(base) => install_ripwire_from_base(&base, &dest_path, None, cancel).await,
        None => {
            // Pin default auto-installs to the verified release (`v0.7.2`) so
            // upstream span/schema changes cannot silently break CI or edits,
            // and avoid hitting the unauthenticated GitHub latest-release API.
            install_from_endpoints(
                DEFAULT_LATEST_API_URL,
                DEFAULT_DOWNLOAD_BASE_URL,
                &dest_path,
                Some(RIPWIRE_PINNED_VERSION),
                None,
                cancel,
            )
            .await
        }
    }
}

/// Downloads, verifies (mandatory `.sha256`), extracts, probes (`--version`),
/// and atomically installs `ripwire` from an explicit base URL into `dest_path`.
///
/// Expected layout under `base_url`:
/// - `GET {base_url}/releases/latest` returning JSON `{ "tag_name": "vX.Y.Z" }`
///   (skipped when `version_hint` is provided; falls back to
///   [`RIPWIRE_PINNED_VERSION`] on error/403/429).
/// - `GET {base_url}/releases/download/{tag}/{asset}`
/// - `GET {base_url}/releases/download/{tag}/{asset}.sha256`
pub async fn install_ripwire_from_base(
    base_url: &str,
    dest_path: &Path,
    version_hint: Option<&str>,
    cancel: Option<&CancellationToken>,
) -> Result<PathBuf, RipwireInstallError> {
    let parsed_base = validate_endpoint_url(base_url, true)?;
    let trimmed = parsed_base.as_str().trim_end_matches('/');
    let latest_url = format!("{trimmed}/releases/latest");
    let download_base = format!("{trimmed}/releases/download");
    let override_origin = Some(url_origin(&parsed_base));
    install_from_endpoints(
        &latest_url,
        &download_base,
        dest_path,
        version_hint,
        override_origin,
        cancel,
    )
    .await
}

async fn install_from_endpoints(
    latest_api_url: &str,
    download_base_url: &str,
    dest_path: &Path,
    version_hint: Option<&str>,
    override_origin: Option<(String, String, Option<u16>)>,
    cancel: Option<&CancellationToken>,
) -> Result<PathBuf, RipwireInstallError> {
    // Validate platform before making any network calls.
    let _ = ripwire_asset_for(
        std::env::consts::OS,
        std::env::consts::ARCH,
        RIPWIRE_PINNED_VERSION,
    )?;

    let client = build_http_client(override_origin.clone())?;
    let version = match version_hint.map(str::trim).filter(|s| !s.is_empty()) {
        Some(v) => v.to_owned(),
        None => resolve_latest_version(&client, latest_api_url, cancel).await,
    };

    let (asset_name, format) =
        ripwire_asset_for(std::env::consts::OS, std::env::consts::ARCH, &version)?;
    let base_trim = download_base_url.trim_end_matches('/');
    let asset_url = format!("{base_trim}/{version}/{asset_name}");
    let sha_url = format!("{asset_url}.sha256");

    let _ = validate_endpoint_url(&asset_url, override_origin.is_some())?;
    let _ = validate_endpoint_url(&sha_url, override_origin.is_some())?;

    let expected_sha256 = fetch_sha256_sidecar(&client, &sha_url, &asset_name, cancel).await?;

    let dest_dir = dest_path.parent().ok_or_else(|| {
        RipwireInstallError::new(
            "invalid_destination",
            format!("invalid managed ripwire path: {}", dest_path.display()),
        )
    })?;
    tokio::fs::create_dir_all(dest_dir).await.map_err(|e| {
        RipwireInstallError::new(
            "io_error",
            format!("failed to create {}: {e}", dest_dir.display()),
        )
    })?;

    let part_path = dest_dir.join(format!(".{asset_name}.part"));
    download_resumable(&client, &asset_url, &part_path, cancel).await?;

    let digest = ExpectedDigest::Sha256(expected_sha256);
    if let Err(err) = digest.verify_file(&part_path) {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(RipwireInstallError::new(
            "checksum_mismatch",
            format!(
                "SHA-256 verification failed for {asset_name}: {err}. \
                 Partial file removed; retry or install manually with `{RIPWIRE_INSTALL_CMD}`"
            ),
        ));
    }

    let extract_dir = tempfile::tempdir_in(dest_dir).map_err(|e| {
        RipwireInstallError::new(
            "io_error",
            format!(
                "failed to create staging dir in {}: {e}",
                dest_dir.display()
            ),
        )
    })?;
    let exe_name = ripwire_exe_name(cfg!(windows));
    let extracted = match extract_archive(&part_path, extract_dir.path(), format, exe_name) {
        Ok(paths) => paths,
        Err(err) => {
            let _ = tokio::fs::remove_file(&part_path).await;
            return Err(RipwireInstallError::new(
                "extract_failed",
                format!("failed to extract {asset_name}: {err}"),
            ));
        }
    };

    let Some(extracted_bin) = find_extracted_binary(&extracted, exe_name) else {
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(RipwireInstallError::new(
            "binary_missing",
            format!("archive {asset_name} did not contain executable `{exe_name}`"),
        ));
    };

    let staged_path = dest_dir.join(format!(".ripwire.staged.{}", crate::util::unique()));
    if let Err(err) = stage_executable(&extracted_bin, &staged_path) {
        let _ = tokio::fs::remove_file(&staged_path).await;
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(err);
    }
    drop(extract_dir);

    if let Err(err) = probe_binary_version(&staged_path, cancel).await {
        let _ = tokio::fs::remove_file(&staged_path).await;
        let _ = tokio::fs::remove_file(&part_path).await;
        return Err(err);
    }

    if let Err(err) = swap_staged_into_dest(&staged_path, dest_path) {
        let _ = tokio::fs::remove_file(&staged_path).await;
        return Err(err);
    }

    let _ = tokio::fs::remove_file(&part_path).await;
    Ok(dest_path.to_path_buf())
}

fn build_http_client(
    override_origin: Option<(String, String, Option<u16>)>,
) -> Result<Client, RipwireInstallError> {
    let allow_origin = Arc::new(override_origin);
    let policy = Policy::custom(move |attempt| {
        if attempt.previous().len() >= 5 {
            return attempt.error("too many redirects");
        }
        let url = attempt.url();
        let host = url.host_str().unwrap_or("");
        let scheme = url.scheme();
        let allowed_github = scheme == "https"
            && ALLOWED_GITHUB_HOSTS
                .iter()
                .any(|h| h.eq_ignore_ascii_case(host));
        let matches_override = allow_origin.as_ref().as_ref().is_some_and(|orig| {
            url_origin(url) == *orig
                && (scheme == "https" || (scheme == "http" && is_loopback_host(host)))
        });
        if allowed_github || matches_override {
            attempt.follow()
        } else {
            let redacted = redact_url(url.as_str());
            attempt.error(format!("redirect blocked to disallowed host {redacted}"))
        }
    });

    Client::builder()
        .user_agent(USER_AGENT)
        .connect_timeout(Duration::from_secs(20))
        .read_timeout(Duration::from_secs(60))
        .redirect(policy)
        .build()
        .map_err(|e| {
            RipwireInstallError::new("http_client", format!("failed to build HTTP client: {e}"))
        })
}
