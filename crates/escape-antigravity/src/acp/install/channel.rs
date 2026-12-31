use std::path::Path;

use serde::{Deserialize, Serialize};

use super::super::archive::{ArchiveFormat, sha256_hex};
use super::super::discovery::RuntimeVersion;
use super::ANTIGRAVITY_CLI_STORAGE_PREFIX;

/// Verified downloadable Antigravity CLI release artifact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAsset {
    /// Semantic version string (`1.5.22`).
    pub version: String,
    /// Verified HTTPS download URL.
    pub url: String,
    /// Expected SHA-512 hex digest (128 lowercase chars), if supplied by channel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha512: Option<String>,
    /// Expected SHA-256 hex digest (64 lowercase chars), if supplied by registry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// Executable filename expected after extraction (`antigravity` or `agy.exe`).
    pub executable_name: String,
    /// Archive packaging format.
    pub format: ArchiveFormat,
}

impl ReleaseAsset {
    /// Stable 64-hex release directory identifier derived from version + URL + digest.
    #[must_use]
    pub fn release_id(&self) -> String {
        let digest = self
            .sha512
            .as_deref()
            .or(self.sha256.as_deref())
            .unwrap_or("");
        sha256_hex(format!("{}\n{}\n{digest}", self.version, self.url).as_bytes())
    }
}

/// Target identifier for Google's CLI updater manifests (`linux_amd64`, `darwin_arm64`, etc.).
#[must_use]
pub fn cli_target(os: &str, arch: &str, musl: bool) -> Option<String> {
    let norm_os = match os {
        "linux" => "linux",
        "macos" | "darwin" => "darwin",
        "windows" | "win32" => "windows",
        _ => return None,
    };
    let norm_arch = match arch {
        "x86_64" | "x64" | "amd64" => "amd64",
        "aarch64" | "arm64" => "arm64",
        _ => return None,
    };
    let suffix = if norm_os == "linux" && musl {
        "_musl"
    } else {
        ""
    };
    Some(format!("{norm_os}_{norm_arch}{suffix}"))
}

/// Target key used by the ACP Registry `distribution.binary` map.
///
/// Unlike Google's manifest target ([`cli_target`]) the registry uses
/// `windows-x86_64`, `windows-aarch64`, `linux-x86_64`, `linux-aarch64`,
/// `darwin-x86_64`, and `darwin-aarch64`. Linux musl builds still resolve to the
/// registry's `linux-x86_64` / `linux-aarch64` entries.
#[must_use]
pub fn registry_target(os: &str, arch: &str, musl: bool) -> Option<String> {
    let _ = musl;
    let norm_os = match os {
        "linux" => "linux",
        "macos" | "darwin" => "darwin",
        "windows" | "win32" => "windows",
        _ => return None,
    };
    let norm_arch = match arch {
        "x86_64" | "x64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "aarch64",
        _ => return None,
    };
    Some(format!("{norm_os}-{norm_arch}"))
}

/// Detects whether this Linux process links against musl libc cleanly via `ldd --version`
/// and glibc loader presence checks before falling back to `/lib/ld-musl-*`.
///
/// Cached once per process via [`std::sync::OnceLock`] so repeated checks never spawn `ldd`.
#[must_use]
pub fn host_is_musl() -> bool {
    #[cfg(target_os = "linux")]
    {
        static IS_MUSL: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *IS_MUSL.get_or_init(detect_linux_musl)
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

#[cfg(target_os = "linux")]
fn detect_linux_musl() -> bool {
    if cfg!(target_env = "musl") {
        return true;
    }
    if let Ok(out) = std::process::Command::new("ldd").arg("--version").output() {
        let combined = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .to_ascii_lowercase();
        if combined.contains("musl") {
            return true;
        }
        if combined.contains("glibc") || combined.contains("gnu libc") {
            return false;
        }
    }
    let has_glibc_loader = [
        "/lib/x86_64-linux-gnu/libc.so.6",
        "/lib/aarch64-linux-gnu/libc.so.6",
        "/lib64/ld-linux-x86-64.so.2",
        "/lib/ld-linux-aarch64.so.1",
    ]
    .iter()
    .any(|p| Path::new(p).exists());
    if has_glibc_loader {
        return false;
    }
    std::fs::read_dir("/lib")
        .ok()
        .into_iter()
        .flatten()
        .filter_map(std::result::Result::ok)
        .any(|e| e.file_name().to_string_lossy().starts_with("ld-musl-"))
}

/// Validates and decodes an official Google Antigravity CLI updater manifest JSON document.
#[must_use]
pub fn parse_cli_manifest(
    value: &serde_json::Value,
    os: &str,
    arch: &str,
    musl: bool,
) -> Option<ReleaseAsset> {
    cli_target(os, arch, musl)?;
    let version = value.get("version")?.as_str()?.trim();
    if RuntimeVersion::parse(version).is_none()
        || !version
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
        || version.split('.').count() != 3
    {
        return None;
    }
    let url = value.get("url")?.as_str()?.trim();
    let sha512 = value.get("sha512")?.as_str()?.trim();
    if sha512.len() != 128 || !sha512.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    if !valid_official_download_url(url, version, os, arch, musl) {
        return None;
    }
    let is_windows = matches!(os, "windows" | "win32");
    Some(ReleaseAsset {
        version: version.to_owned(),
        url: url.to_owned(),
        sha512: Some(sha512.to_ascii_lowercase()),
        sha256: None,
        executable_name: if is_windows {
            "agy.exe".to_owned()
        } else {
            "antigravity".to_owned()
        },
        format: if is_windows {
            ArchiveFormat::Executable
        } else {
            ArchiveFormat::TarGz
        },
    })
}

fn valid_official_download_url(url: &str, version: &str, os: &str, arch: &str, musl: bool) -> bool {
    let prefix = format!("{ANTIGRAVITY_CLI_STORAGE_PREFIX}{version}-");
    let Some(rest) = url.strip_prefix(&prefix) else {
        return false;
    };
    let Some((ts, tail)) = rest.split_once('/') else {
        return false;
    };
    if ts.is_empty() || !ts.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    tail == expected_storage_suffix(os, arch, musl)
}

fn expected_storage_suffix(os: &str, arch: &str, musl: bool) -> String {
    let is_win = matches!(os, "windows" | "win32");
    let is_mac = matches!(os, "macos" | "darwin");
    let os_label = if is_mac {
        "mac"
    } else if is_win {
        "windows"
    } else {
        "linux"
    };
    let os_folder = if is_win {
        "windows"
    } else if is_mac {
        "darwin"
    } else {
        "linux"
    };
    let is_arm = matches!(arch, "aarch64" | "arm64");
    let cpu = if is_arm { "arm64" } else { "x64" };
    let folder_cpu = if is_arm { "arm" } else { "x64" };
    let suffix = if os == "linux" && musl { "_musl" } else { "" };
    let folder_suffix = if os == "linux" && musl { "-musl" } else { "" };
    let ext = if is_win { "exe" } else { "tar.gz" };
    format!("{os_folder}-{folder_cpu}{folder_suffix}/cli_{os_label}_{cpu}{suffix}.{ext}")
}

/// Registry archive URLs must use HTTPS; loopback HTTP is permitted for local
/// mirrors and offline tests (SHA-256/SHA-512 verification stays mandatory).
fn valid_registry_archive_url(url: &str) -> bool {
    if url.starts_with("https://") {
        return true;
    }
    url::Url::parse(url).is_ok_and(|parsed| {
        parsed.scheme() == "http"
            && parsed.host_str().is_some_and(|host| {
                host.eq_ignore_ascii_case("localhost") || host == "127.0.0.1" || host == "::1"
            })
    })
}

/// Parses an ACP Registry `registry.json` document to locate an Antigravity binary entry.
///
/// Accepts both the current registry id `antigravity-acp` (preferred) and the
/// legacy `antigravity` id used by older fixtures/registries.
#[must_use]
pub fn parse_acp_registry_asset(value: &serde_json::Value, target: &str) -> Option<ReleaseAsset> {
    let agents = value.get("agents")?.as_array()?;
    let find_agent = |id: &str| {
        agents
            .iter()
            .find(|a| a.get("id").and_then(serde_json::Value::as_str) == Some(id))
    };
    let agent = find_agent("antigravity-acp").or_else(|| find_agent("antigravity"))?;
    let version = agent.get("version")?.as_str()?.trim();
    RuntimeVersion::parse(version)?;
    let bin_entry = agent.get("distribution")?.get("binary")?.get(target)?;
    let url = bin_entry.get("archive")?.as_str()?.trim();
    if !valid_registry_archive_url(url) {
        return None;
    }
    let cmd_raw = bin_entry
        .get("cmd")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("antigravity")
        .trim_start_matches("./");
    if cmd_raw.is_empty()
        || cmd_raw.contains("..")
        || cmd_raw.starts_with('/')
        || cmd_raw.starts_with('\\')
    {
        return None;
    }
    let sha256 = bin_entry
        .get("sha256")
        .and_then(serde_json::Value::as_str)
        .filter(|s| s.len() == 64 && s.chars().all(|c| c.is_ascii_hexdigit()))
        .map(str::to_ascii_lowercase);
    let url_path = url::Url::parse(url).map_or_else(
        |_| url.split(['?', '#']).next().unwrap_or(url).to_owned(),
        |u| u.path().to_owned(),
    );
    let format = if Path::new(&url_path)
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("zip"))
    {
        ArchiveFormat::Zip
    } else if url_path.to_ascii_lowercase().ends_with(".tar.gz")
        || Path::new(&url_path)
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("tgz"))
    {
        ArchiveFormat::TarGz
    } else {
        ArchiveFormat::Executable
    };
    Some(ReleaseAsset {
        version: version.to_owned(),
        url: url.to_owned(),
        sha512: None,
        sha256,
        executable_name: Path::new(cmd_raw)
            .file_name()
            .and_then(|f| f.to_str())
            .unwrap_or("antigravity")
            .to_owned(),
        format,
    })
}

pub(super) fn parse_test_manifest(value: &serde_json::Value) -> Option<ReleaseAsset> {
    let version = value.get("version")?.as_str()?.trim();
    RuntimeVersion::parse(version)?;
    let url = value.get("url")?.as_str()?.trim();
    let sha512 = value
        .get("sha512")
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase);
    let sha256 = value
        .get("sha256")
        .and_then(serde_json::Value::as_str)
        .map(str::to_ascii_lowercase);
    let executable_name = value
        .get("executable_name")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("antigravity")
        .to_owned();
    let format = match value.get("format").and_then(serde_json::Value::as_str) {
        Some("zip") => ArchiveFormat::Zip,
        Some("executable") => ArchiveFormat::Executable,
        _ => ArchiveFormat::TarGz,
    };
    Some(ReleaseAsset {
        version: version.to_owned(),
        url: url.to_owned(),
        sha512,
        sha256,
        executable_name,
        format,
    })
}

/// Determines available bytes on the filesystem containing `dir`.
///
/// Unix uses POSIX `df -Pk`; Windows queries the drive's free space through a
/// hidden, bounded PowerShell/`DriveInfo` probe (`CREATE_NO_WINDOW`). Returns
/// `None` when the probe fails so the caller can skip the disk precheck instead
/// of blocking installation.
pub async fn available_disk_bytes(dir: &Path) -> Option<u64> {
    let mut probe = dir.to_path_buf();
    while !probe.exists() {
        probe = probe.parent()?.to_path_buf();
    }
    #[cfg(unix)]
    {
        let out = tokio::process::Command::new("df")
            .arg("-Pk")
            .arg(&probe)
            .output()
            .await
            .ok()?;
        if !out.status.success() {
            return None;
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        parse_df_pk_available_bytes(&stdout)
    }
    #[cfg(windows)]
    {
        let mut command = tokio::process::Command::new("powershell.exe");
        command
            .args([
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                "$p = $env:ESCAPE_DISK_PROBE_PATH; \
                 if ([string]::IsNullOrEmpty($p)) { exit 2 }; \
                 $root = [System.IO.Path]::GetPathRoot($p); \
                 if ([string]::IsNullOrEmpty($root)) { exit 2 }; \
                 $drive = New-Object System.IO.DriveInfo($root); \
                 [string]$drive.AvailableFreeSpace",
            ])
            .env("ESCAPE_DISK_PROBE_PATH", &probe)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        command.creation_flags(super::CREATE_NO_WINDOW);
        let out = tokio::time::timeout(super::DISK_PROBE_TIMEOUT, command.output())
            .await
            .ok()?
            .ok()?;
        if !out.status.success() {
            return None;
        }
        parse_powershell_available_bytes(&String::from_utf8_lossy(&out.stdout))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = probe;
        None
    }
}

/// Tolerant parser for the PowerShell free-space probe output.
///
/// Scans output lines for the first line that is a plain decimal byte count,
/// ignoring leading warnings or blank lines.
#[cfg_attr(not(windows), allow(dead_code))]
pub(super) fn parse_powershell_available_bytes(stdout: &str) -> Option<u64> {
    stdout.lines().find_map(|line| {
        let trimmed = line.trim();
        if !trimmed.is_empty() && trimmed.chars().all(|c| c.is_ascii_digit()) {
            trimmed.parse::<u64>().ok()
        } else {
            None
        }
    })
}

/// Parser for POSIX `df -Pk` output (used by the Unix disk probe; compiled on all
/// hosts so its table-driven tests also run on Windows builds).
#[cfg_attr(not(unix), allow(dead_code))]
pub(super) fn parse_df_pk_available_bytes(stdout: &str) -> Option<u64> {
    let data_line = stdout.lines().skip(1).find(|l| !l.trim().is_empty())?;
    let tokens: Vec<&str> = data_line.split_whitespace().collect();
    // POSIX `df -Pk`: `<fs> <1024-blocks> <used> <available> <capacity%> <mount>` where `<fs>` or
    // `<mount>` may contain spaces, while `<capacity%>` is preceded by the three u64 counts.
    for idx in 4..tokens.len() {
        let cap = tokens[idx];
        if let Some(pct) = cap.strip_suffix('%')
            && !pct.is_empty()
            && pct.chars().all(|c| c.is_ascii_digit())
            && tokens[idx - 3].parse::<u64>().is_ok()
            && tokens[idx - 2].parse::<u64>().is_ok()
            && let Ok(kb) = tokens[idx - 1].parse::<u64>()
        {
            return kb.checked_mul(1024);
        }
    }
    let kb = tokens.get(3)?.parse::<u64>().ok()?;
    kb.checked_mul(1024)
}
