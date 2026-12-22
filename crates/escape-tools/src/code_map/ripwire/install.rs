//! Cross-platform, SHA-256-verified, resumable auto-installer for `redhat-et/ripwire`.
//!
//! All network calls use HTTPS by default (pinned to GitHub release hosts).
//! Loopback `http://` (`127.0.0.1`, `::1`, `localhost`) is permitted only when
//! [`RIPWIRE_RELEASE_BASE_ENV`] is explicitly set or when calling
//! [`install_ripwire_from_base`] directly (mirrors / offline tests).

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
        let _ = fs::remove_file(&part_path);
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
            let _ = fs::remove_file(&part_path);
            return Err(RipwireInstallError::new(
                "extract_failed",
                format!("failed to extract {asset_name}: {err}"),
            ));
        }
    };

    let extracted_bin = find_extracted_binary(&extracted, exe_name).ok_or_else(|| {
        let _ = fs::remove_file(&part_path);
        RipwireInstallError::new(
            "binary_missing",
            format!("archive {asset_name} did not contain executable `{exe_name}`"),
        )
    })?;

    let staged_path = dest_dir.join(format!(".ripwire.staged.{}", crate::util::unique()));
    if let Err(err) = stage_executable(&extracted_bin, &staged_path) {
        let _ = fs::remove_file(&staged_path);
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }
    drop(extract_dir);

    if let Err(err) = probe_binary_version(&staged_path, cancel).await {
        let _ = fs::remove_file(&staged_path);
        let _ = fs::remove_file(&part_path);
        return Err(err);
    }

    if let Err(err) = swap_staged_into_dest(&staged_path, dest_path) {
        let _ = fs::remove_file(&staged_path);
        return Err(err);
    }

    let _ = fs::remove_file(&part_path);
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

fn validate_endpoint_url(raw: &str, allow_loopback_http: bool) -> Result<Url, RipwireInstallError> {
    let url = Url::parse(raw).map_err(|e| {
        RipwireInstallError::new("invalid_url", format!("invalid ripwire release URL: {e}"))
    })?;
    let host = url.host_str().unwrap_or("");
    match url.scheme() {
        "https" => {
            if !allow_loopback_http
                && !ALLOWED_GITHUB_HOSTS
                    .iter()
                    .any(|h| h.eq_ignore_ascii_case(host))
            {
                return Err(RipwireInstallError::new(
                    "disallowed_host",
                    format!("disallowed ripwire release host: {}", redact_url(raw)),
                ));
            }
            Ok(url)
        }
        "http" if allow_loopback_http && is_loopback_host(host) => Ok(url),
        _ => Err(RipwireInstallError::new(
            "insecure_url",
            format!(
                "refusing insecure non-HTTPS ripwire release URL: {}",
                redact_url(raw)
            ),
        )),
    }
}

fn is_loopback_host(host: &str) -> bool {
    let unbracketed = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host);
    unbracketed.eq_ignore_ascii_case("localhost")
        || unbracketed == "127.0.0.1"
        || unbracketed == "::1"
}

fn url_origin(url: &Url) -> (String, String, Option<u16>) {
    (
        url.scheme().to_ascii_lowercase(),
        url.host_str().unwrap_or("").to_ascii_lowercase(),
        url.port_or_known_default(),
    )
}

/// Strips userinfo, query string, and fragment from URLs surfaced in error messages.
pub(super) fn redact_url(raw: &str) -> String {
    let Ok(mut url) = Url::parse(raw) else {
        return raw.split(['?', '#']).next().unwrap_or(raw).to_owned();
    };
    let _ = url.set_username("");
    let _ = url.set_password(None);
    url.set_query(None);
    url.set_fragment(None);
    url.into()
}

async fn resolve_latest_version(
    client: &Client,
    latest_api_url: &str,
    cancel: Option<&CancellationToken>,
) -> String {
    let req = client
        .get(latest_api_url)
        .header("Accept", "application/vnd.github+json");
    let resp = send_cancellable(req, cancel).await;
    let Ok(Ok(response)) = resp else {
        return RIPWIRE_PINNED_VERSION.to_owned();
    };
    if !response.status().is_success() {
        return RIPWIRE_PINNED_VERSION.to_owned();
    }
    let Ok(body) = read_bytes_cancellable(response, cancel, 256 * 1024).await else {
        return RIPWIRE_PINNED_VERSION.to_owned();
    };
    let Ok(parsed) = serde_json::from_slice::<Value>(&body) else {
        return RIPWIRE_PINNED_VERSION.to_owned();
    };
    parsed
        .get("tag_name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tag| is_safe_version_tag(tag))
        .map_or_else(|| RIPWIRE_PINNED_VERSION.to_owned(), ToOwned::to_owned)
}

fn is_safe_version_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_' | b'+'))
}

async fn fetch_sha256_sidecar(
    client: &Client,
    sha_url: &str,
    asset_name: &str,
    cancel: Option<&CancellationToken>,
) -> Result<String, RipwireInstallError> {
    let mut retries = 0_u32;
    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(RipwireInstallError::cancelled());
        }
        let sent = send_cancellable(client.get(sha_url), cancel).await;
        let response = match sent {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                if retries >= MAX_DOWNLOAD_RETRIES {
                    return Err(RipwireInstallError::new(
                        "checksum_missing",
                        format!(
                            "failed to fetch SHA-256 sidecar {}: {err}",
                            redact_url(sha_url)
                        ),
                    ));
                }
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            Err(cancel_err) => return Err(cancel_err),
        };
        let status = response.status();
        if !status.is_success() {
            if is_transient_status(status) && retries < MAX_DOWNLOAD_RETRIES {
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            return Err(RipwireInstallError::new(
                "checksum_missing",
                format!(
                    "SHA-256 sidecar {} returned HTTP {status}; refusing unverified install",
                    redact_url(sha_url)
                ),
            ));
        }
        let body = read_bytes_cancellable(response, cancel, MAX_SIDECAR_BYTES).await?;
        let text = std::str::from_utf8(&body).map_err(|_| {
            RipwireInstallError::new("checksum_malformed", "SHA-256 sidecar is not valid UTF-8")
        })?;
        return parse_sha256_sidecar(text, asset_name);
    }
}

pub(super) fn parse_sha256_sidecar(
    text: &str,
    expected_asset_name: &str,
) -> Result<String, RipwireInstallError> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .ok_or_else(|| {
            RipwireInstallError::new("checksum_malformed", "SHA-256 sidecar is empty")
        })?;
    let mut parts = line.split_whitespace();
    let hex = parts.next().unwrap_or("");
    if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(RipwireInstallError::new(
            "checksum_malformed",
            format!("SHA-256 sidecar digest is malformed for {expected_asset_name}"),
        ));
    }
    if let Some(raw_name) = parts.next() {
        let cleaned = raw_name.trim_start_matches('*');
        let base = cleaned.rsplit(['/', '\\']).next().unwrap_or(cleaned);
        if !base.is_empty() && base != expected_asset_name {
            return Err(RipwireInstallError::new(
                "checksum_malformed",
                format!(
                    "SHA-256 sidecar filename `{base}` does not match asset `{expected_asset_name}`"
                ),
            ));
        }
    }
    Ok(hex.to_ascii_lowercase())
}

#[allow(clippy::too_many_lines)]
async fn download_resumable(
    client: &Client,
    url: &str,
    part_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), RipwireInstallError> {
    let mut file_bytes = match tokio::fs::metadata(part_path).await {
        Ok(meta) if meta.len() <= MAX_RIPWIRE_ARCHIVE_BYTES => meta.len(),
        Ok(_) => {
            let _ = tokio::fs::remove_file(part_path).await;
            0
        }
        Err(_) => 0,
    };
    let mut retries = 0_u32;
    let mut resets = 0_u32;

    loop {
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(RipwireInstallError::cancelled());
        }
        let mut req = client.get(url);
        if file_bytes > 0 {
            req = req.header("Range", format!("bytes={file_bytes}-"));
        }

        let response = match send_cancellable(req, cancel).await {
            Ok(Ok(r)) => r,
            Ok(Err(err)) => {
                if retries >= MAX_DOWNLOAD_RETRIES {
                    return Err(RipwireInstallError::new(
                        "download_failed",
                        format!(
                            "failed downloading {} after {retries} retries: {err}",
                            redact_url(url)
                        ),
                    ));
                }
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            Err(cancel_err) => return Err(cancel_err),
        };

        let status = response.status();
        if status == StatusCode::RANGE_NOT_SATISFIABLE {
            if resets >= MAX_RANGE_RESETS {
                let _ = tokio::fs::remove_file(part_path).await;
                return Err(RipwireInstallError::new(
                    "download_failed",
                    format!(
                        "server repeatedly returned HTTP 416 for {}",
                        redact_url(url)
                    ),
                ));
            }
            resets += 1;
            file_bytes = 0;
            let _ = tokio::fs::remove_file(part_path).await;
            continue;
        }

        if !status.is_success() && status != StatusCode::PARTIAL_CONTENT {
            if is_transient_status(status) && retries < MAX_DOWNLOAD_RETRIES {
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
                continue;
            }
            return Err(RipwireInstallError::new(
                "download_failed",
                format!("downloading {} failed with HTTP {status}", redact_url(url)),
            ));
        }

        if file_bytes > 0 && status == StatusCode::OK {
            // Server ignored Range header; discard partial file and restart from byte 0.
            file_bytes = 0;
            let _ = tokio::fs::remove_file(part_path).await;
        } else if file_bytes > 0 && status == StatusCode::PARTIAL_CONTENT {
            let valid_range = response
                .headers()
                .get("content-range")
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
                .is_some_and(|(start, total)| {
                    start == file_bytes && total.is_none_or(|t| t <= MAX_RIPWIRE_ARCHIVE_BYTES)
                });
            if !valid_range {
                if resets >= MAX_RANGE_RESETS {
                    let _ = tokio::fs::remove_file(part_path).await;
                    return Err(RipwireInstallError::new(
                        "download_failed",
                        format!("invalid Content-Range response for {}", redact_url(url)),
                    ));
                }
                resets += 1;
                file_bytes = 0;
                let _ = tokio::fs::remove_file(part_path).await;
                continue;
            }
        }

        if let Some(len) = response.content_length()
            && file_bytes.saturating_add(len) > MAX_RIPWIRE_ARCHIVE_BYTES
        {
            let _ = tokio::fs::remove_file(part_path).await;
            return Err(RipwireInstallError::new(
                "archive_too_large",
                format!("ripwire release archive exceeds {MAX_RIPWIRE_ARCHIVE_BYTES} byte limit"),
            ));
        }

        let mut file = tokio::fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(part_path)
            .await
            .map_err(|e| {
                RipwireInstallError::new(
                    "io_error",
                    format!("failed to open {}: {e}", part_path.display()),
                )
            })?;
        file.set_len(file_bytes).await.map_err(|e| {
            RipwireInstallError::new(
                "io_error",
                format!("failed to align {}: {e}", part_path.display()),
            )
        })?;
        file.seek(std::io::SeekFrom::Start(file_bytes))
            .await
            .map_err(|e| {
                RipwireInstallError::new(
                    "io_error",
                    format!("failed to seek {}: {e}", part_path.display()),
                )
            })?;

        let stream_err =
            stream_response_chunks(response, &mut file, &mut file_bytes, part_path, cancel).await;
        file.flush().await.map_err(|e| {
            RipwireInstallError::new(
                "io_error",
                format!("failed to flush {}: {e}", part_path.display()),
            )
        })?;
        drop(file);

        match stream_err {
            Ok(()) => return Ok(()),
            Err(StreamOutcome::Fatal(err)) => return Err(err),
            Err(StreamOutcome::Retryable(msg)) => {
                if retries >= MAX_DOWNLOAD_RETRIES {
                    return Err(RipwireInstallError::new(
                        "download_failed",
                        format!(
                            "download stream for {} failed after {retries} retries: {msg}",
                            redact_url(url)
                        ),
                    ));
                }
                retries += 1;
                cancellable_sleep(retry_delay(retries), cancel).await?;
            }
        }
    }
}

enum StreamOutcome {
    Fatal(RipwireInstallError),
    Retryable(String),
}

async fn stream_response_chunks(
    mut response: Response,
    file: &mut tokio::fs::File,
    file_bytes: &mut u64,
    part_path: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), StreamOutcome> {
    loop {
        let next = if let Some(tok) = cancel {
            tokio::select! {
                () = tok.cancelled() => return Err(StreamOutcome::Fatal(RipwireInstallError::cancelled())),
                chunk = response.chunk() => chunk,
            }
        } else {
            response.chunk().await
        };

        match next {
            Ok(Some(chunk)) => {
                let next_total = file_bytes.saturating_add(chunk.len() as u64);
                if next_total > MAX_RIPWIRE_ARCHIVE_BYTES {
                    let _ = tokio::fs::remove_file(part_path).await;
                    return Err(StreamOutcome::Fatal(RipwireInstallError::new(
                        "archive_too_large",
                        format!(
                            "ripwire release archive exceeds {MAX_RIPWIRE_ARCHIVE_BYTES} byte limit"
                        ),
                    )));
                }
                file.write_all(&chunk).await.map_err(|e| {
                    StreamOutcome::Fatal(RipwireInstallError::new(
                        "io_error",
                        format!("failed writing {}: {e}", part_path.display()),
                    ))
                })?;
                *file_bytes = next_total;
            }
            Ok(None) => return Ok(()),
            Err(err) => return Err(StreamOutcome::Retryable(err.to_string())),
        }
    }
}

fn parse_content_range(header: &str) -> Option<(u64, Option<u64>)> {
    let rest = header.trim().strip_prefix("bytes ")?;
    let (range_part, total_part) = rest.split_once('/')?;
    let (start_str, _end_str) = range_part.split_once('-')?;
    let start = start_str.trim().parse::<u64>().ok()?;
    let total = if total_part.trim() == "*" {
        None
    } else {
        Some(total_part.trim().parse::<u64>().ok()?)
    };
    Some((start, total))
}

async fn send_cancellable(
    req: reqwest::RequestBuilder,
    cancel: Option<&CancellationToken>,
) -> Result<reqwest::Result<Response>, RipwireInstallError> {
    if let Some(tok) = cancel {
        tokio::select! {
            () = tok.cancelled() => Err(RipwireInstallError::cancelled()),
            res = req.send() => Ok(res),
        }
    } else {
        Ok(req.send().await)
    }
}

async fn read_bytes_cancellable(
    mut response: Response,
    cancel: Option<&CancellationToken>,
    max_bytes: usize,
) -> Result<Vec<u8>, RipwireInstallError> {
    let mut buf = Vec::new();
    loop {
        let next = if let Some(tok) = cancel {
            tokio::select! {
                () = tok.cancelled() => return Err(RipwireInstallError::cancelled()),
                chunk = response.chunk() => chunk,
            }
        } else {
            response.chunk().await
        };
        match next {
            Ok(Some(chunk)) => {
                if buf.len().saturating_add(chunk.len()) > max_bytes {
                    return Err(RipwireInstallError::new(
                        "response_too_large",
                        "response exceeded maximum expected size",
                    ));
                }
                buf.extend_from_slice(&chunk);
            }
            Ok(None) => return Ok(buf),
            Err(err) => {
                return Err(RipwireInstallError::new(
                    "download_failed",
                    format!("failed reading HTTP response body: {err}"),
                ));
            }
        }
    }
}

fn is_transient_status(status: StatusCode) -> bool {
    status.is_server_error()
        || status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
}

fn retry_delay(retry_index: u32) -> Duration {
    let shift = retry_index.saturating_sub(1).min(8);
    RETRY_BASE_DELAY
        .saturating_mul(1_u32 << shift)
        .min(RETRY_MAX_DELAY)
}

async fn cancellable_sleep(
    delay: Duration,
    cancel: Option<&CancellationToken>,
) -> Result<(), RipwireInstallError> {
    if let Some(tok) = cancel {
        tokio::select! {
            () = tok.cancelled() => Err(RipwireInstallError::cancelled()),
            () = tokio::time::sleep(delay) => Ok(()),
        }
    } else {
        tokio::time::sleep(delay).await;
        Ok(())
    }
}

fn find_extracted_binary(paths: &[PathBuf], exe_name: &str) -> Option<PathBuf> {
    paths
        .iter()
        .find(|p| {
            p.file_name().and_then(OsStr::to_str).is_some_and(|name| {
                if cfg!(windows) {
                    name.eq_ignore_ascii_case(exe_name)
                } else {
                    name == exe_name
                }
            }) && fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && !m.file_type().is_symlink())
        })
        .cloned()
}

fn stage_executable(source: &Path, staged: &Path) -> Result<(), RipwireInstallError> {
    match fs::rename(source, staged) {
        Ok(()) => {}
        Err(_) => {
            fs::copy(source, staged).map_err(|e| {
                RipwireInstallError::new("io_error", format!("failed to stage ripwire binary: {e}"))
            })?;
        }
    }
    set_executable_mode(staged, true).map_err(|e| {
        RipwireInstallError::new(
            "io_error",
            format!("failed to set executable mode on staged ripwire: {e}"),
        )
    })?;
    if let Ok(file) = File::open(staged) {
        let _ = file.sync_all();
    }
    Ok(())
}

async fn probe_binary_version(
    binary: &Path,
    cancel: Option<&CancellationToken>,
) -> Result<(), RipwireInstallError> {
    if cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err(RipwireInstallError::cancelled());
    }
    let mut cmd = Command::new(binary);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_clear()
        .kill_on_drop(true);
    for (k, v) in std::env::vars_os() {
        if k.to_str()
            .is_some_and(|name| is_allowed_ripwire_env_for(name, cfg!(windows)))
        {
            cmd.env(k, v);
        }
    }
    #[cfg(windows)]
    crate::util::hide_console_tokio(&mut cmd);

    let child = cmd.spawn().map_err(|e| {
        RipwireInstallError::new(
            "probe_failed",
            format!("downloaded ripwire binary failed to launch during `--version` probe: {e}"),
        )
    })?;
    let wait_fut = child.wait_with_output();
    let result = if let Some(tok) = cancel {
        tokio::select! {
            () = tok.cancelled() => return Err(RipwireInstallError::cancelled()),
            res = tokio::time::timeout(PROBE_TIMEOUT, wait_fut) => res,
        }
    } else {
        tokio::time::timeout(PROBE_TIMEOUT, wait_fut).await
    };

    let output = match result {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => {
            return Err(RipwireInstallError::new(
                "probe_failed",
                format!("failed waiting for ripwire `--version` probe: {e}"),
            ));
        }
        Err(_) => {
            return Err(RipwireInstallError::new(
                "probe_failed",
                "downloaded ripwire binary timed out during `--version` probe",
            ));
        }
    };

    if output.status.success() {
        return Ok(());
    }

    let is_sigill = output.status.code() == Some(132) || is_illegal_instruction(output.status);
    let stderr_snippet = super::trimmed_stderr(&output.stderr).unwrap_or_default();
    if is_sigill {
        return Err(RipwireInstallError::new(
            "probe_failed",
            format!(
                "downloaded ripwire binary aborted with illegal instruction (SIGILL / exit 132). \
                 Upstream Linux x64 builds target `x86-64-v3` (AVX2); build from source at \
                 https://github.com/{RIPWIRE_GITHUB_REPO} or supply a compatible binary via RIPWIRE_PATH."
            ),
        ));
    }
    Err(RipwireInstallError::new(
        "probe_failed",
        format!(
            "downloaded ripwire binary failed `--version` probe (status {}){}",
            output
                .status
                .code()
                .map_or_else(|| "signal".to_owned(), |c| c.to_string()),
            if stderr_snippet.is_empty() {
                String::new()
            } else {
                format!(": {stderr_snippet}")
            }
        ),
    ))
}

#[cfg(unix)]
fn is_illegal_instruction(status: std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt as _;
    status.signal() == Some(4)
}

#[cfg(not(unix))]
fn is_illegal_instruction(_status: std::process::ExitStatus) -> bool {
    false
}

/// Atomically replaces `dest_path` with `staged_path` via a `.old` backup swap,
/// rolling back the original executable if the promotion rename fails.
pub(super) fn swap_staged_into_dest(
    staged_path: &Path,
    dest_path: &Path,
) -> Result<(), RipwireInstallError> {
    let dest_dir = dest_path.parent().unwrap_or_else(|| Path::new("."));
    let dest_name = dest_path
        .file_name()
        .and_then(OsStr::to_str)
        .unwrap_or("ripwire");
    let mut backup_path = dest_dir.join(format!(".{dest_name}.old"));
    if backup_path.exists() && fs::remove_file(&backup_path).is_err() {
        backup_path = dest_dir.join(format!(".{dest_name}.old.{}", crate::util::unique()));
    }

    let moved_backup = match fs::rename(dest_path, &backup_path) {
        Ok(()) => true,
        Err(err) if err.kind() == ErrorKind::NotFound => false,
        Err(err) => {
            return Err(RipwireInstallError::new(
                "install_failed",
                format!(
                    "failed moving existing {} aside to backup: {err}",
                    dest_path.display()
                ),
            ));
        }
    };

    if let Err(err) = fs::rename(staged_path, dest_path) {
        if moved_backup {
            let _ = fs::rename(&backup_path, dest_path);
        }
        return Err(RipwireInstallError::new(
            "install_failed",
            format!(
                "failed promoting staged binary into {}: {err}",
                dest_path.display()
            ),
        ));
    }

    if moved_backup {
        // Best effort: on Windows a running old executable may stay locked until exit.
        let _ = fs::remove_file(&backup_path);
    }
    Ok(())
}

#[cfg(test)]
#[path = "install_tests.rs"]
mod tests;
