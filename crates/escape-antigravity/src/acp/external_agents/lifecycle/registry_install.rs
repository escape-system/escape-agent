//! Verified ACP Registry and GitHub Release binary-archive installer
//! (HTTPS-only with safe redirects, mandatory SHA-256 digest, RAII staging cleanup).

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use escape_types::{
    ExternalAgentDescriptor, ExternalAgentInstallKind, ExternalAgentInstallPhase,
    ExternalAgentInstallState,
};
use serde_json::Value;
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use crate::acp::archive::{
    ArchiveFormat, ExpectedDigest, MAX_ARCHIVE_TOTAL_BYTES, extract_archive, set_executable_mode,
    sha256_hex,
};
use crate::acp::discovery::probe_version_string;
use crate::acp::error::{AcpError, Result};
use crate::acp::install::{host_is_musl, registry_target, unlock_tree_if_exists};

use super::http::{
    GITHUB_API_BASE, StagingGuard, fetch_json_bounded, is_allowed_remote_url_str,
    shared_http_client,
};
use super::installer::{PROBE_TIMEOUT, commit_release, read_active_rel};
use super::parser::{is_valid_github_repo, normalize_version_banner};

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);
const PROGRESS_MIN_DELTA_BYTES: u64 = 256 * 1024;
const PROGRESS_MIN_INTERVAL: Duration = Duration::from_millis(120);
const GITHUB_ACCEPT: &str = "application/vnd.github+json";

#[derive(Debug, Clone)]
pub(super) struct VerifiedRegistryArchive {
    pub(super) version: String,
    pub(super) url: String,
    pub(super) sha256: String,
    pub(super) executable_name: String,
    pub(super) format: ArchiveFormat,
}

pub(super) async fn fetch_verified_registry_archive(
    registry_url: &str,
    registry_id: &str,
) -> Result<Option<VerifiedRegistryArchive>> {
    let is_musl = host_is_musl();
    let target = registry_target(std::env::consts::OS, std::env::consts::ARCH, is_musl)
        .ok_or_else(|| {
            AcpError::RuntimeNotFound(format!(
                "unsupported platform {}/{}",
                std::env::consts::OS,
                std::env::consts::ARCH
            ))
        })?;
    let json = fetch_json_bounded(registry_url, "ACP Registry", None).await?;
    if is_musl {
        let musl_target = format!("{target}-musl");
        if let Some(asset) = parse_verified_archive(&json, registry_id, &musl_target) {
            return Ok(Some(asset));
        }
    }
    Ok(parse_verified_archive(&json, registry_id, &target))
}

/// Fetches a SHA-256-verified `.tar.gz` or `.zip` asset from a GitHub Release (`owner/repo`).
pub(super) async fn fetch_verified_github_release_archive(
    repo: &str,
    descriptor: &ExternalAgentDescriptor,
) -> Result<Option<VerifiedRegistryArchive>> {
    if !is_valid_github_repo(repo) {
        return Err(AcpError::InvalidParams(format!(
            "invalid GitHub release repo '{repo}'"
        )));
    }
    let url = format!("{GITHUB_API_BASE}/repos/{}/releases/latest", repo.trim());
    let label = format!("GitHub release {repo}");
    let json = fetch_json_bounded(&url, &label, Some(GITHUB_ACCEPT)).await?;
    let exe = descriptor
        .binary_names
        .first()
        .cloned()
        .unwrap_or_else(|| descriptor.id.clone());
    Ok(parse_github_release_asset(
        &json,
        &exe,
        std::env::consts::OS,
        std::env::consts::ARCH,
        host_is_musl(),
    ))
}

fn parse_github_release_asset(
    release: &Value,
    exe_name: &str,
    os: &str,
    arch: &str,
    musl: bool,
) -> Option<VerifiedRegistryArchive> {
    let version = release
        .get("tag_name")?
        .as_str()?
        .trim()
        .trim_start_matches('v')
        .to_owned();
    if version.is_empty() {
        return None;
    }
    let suffix_candidates: &[&str] = match (os, arch, musl) {
        ("linux", "x86_64" | "x64" | "amd64", false) => &["x86_64-unknown-linux-gnu.tar.gz"],
        ("linux", "x86_64" | "x64" | "amd64", true) => &["x86_64-unknown-linux-musl.tar.gz"],
        ("linux", "aarch64" | "arm64", false) => &["aarch64-unknown-linux-gnu.tar.gz"],
        ("linux", "aarch64" | "arm64", true) => &["aarch64-unknown-linux-musl.tar.gz"],
        ("macos" | "darwin", "x86_64" | "x64" | "amd64", _) => &["x86_64-apple-darwin.tar.gz"],
        ("macos" | "darwin", "aarch64" | "arm64", _) => &["aarch64-apple-darwin.tar.gz"],
        ("windows" | "win32", "x86_64" | "x64" | "amd64", _) => &["x86_64-pc-windows-msvc.zip"],
        ("windows" | "win32", "aarch64" | "arm64", _) => {
            &["aarch64-pc-windows-msvc.zip", "x86_64-pc-windows-msvc.zip"]
        }
        _ => return None,
    };
    let is_windows = matches!(os, "windows" | "win32");
    let exe_file = if is_windows
        && !Path::new(exe_name)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("exe"))
    {
        format!("{exe_name}.exe")
    } else {
        exe_name.to_owned()
    };
    let assets = release.get("assets")?.as_array()?;
    let (matched, matched_suffix) = suffix_candidates.iter().find_map(|suffix| {
        assets.iter().find_map(|asset| {
            let name = asset.get("name")?.as_str()?;
            let lower = name.to_ascii_lowercase();
            (lower.ends_with(suffix)
                && !lower.contains("vulkan")
                && !lower.contains("cuda")
                && !lower.contains("-acp-"))
            .then_some((asset, *suffix))
        })
    })?;
    let download_url = matched.get("browser_download_url")?.as_str()?.trim();
    if !is_allowed_remote_url_str(download_url) {
        return None;
    }
    let sha256 = parse_sha256_field(matched.get("digest")?.as_str()?)?;
    let format = if Path::new(matched_suffix)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        ArchiveFormat::Zip
    } else {
        ArchiveFormat::TarGz
    };
    Some(VerifiedRegistryArchive {
        version,
        url: download_url.to_owned(),
        sha256,
        executable_name: exe_file,
        format,
    })
}

fn parse_sha256_field(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    let hex = trimmed
        .strip_prefix("sha256:")
        .or_else(|| trimmed.strip_prefix("SHA256:"))
        .unwrap_or(trimmed)
        .to_ascii_lowercase();
    (hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit())).then_some(hex)
}

fn parse_verified_archive(
    registry: &Value,
    registry_id: &str,
    target: &str,
) -> Option<VerifiedRegistryArchive> {
    let agent = registry
        .get("agents")?
        .as_array()?
        .iter()
        .find(|entry| entry.get("id").and_then(Value::as_str) == Some(registry_id))?;
    let version = agent.get("version")?.as_str()?.trim().to_owned();
    if version.is_empty() {
        return None;
    }
    let bin = agent.get("distribution")?.get("binary")?.get(target)?;
    let url = bin.get("archive")?.as_str()?.trim();
    if !is_allowed_remote_url_str(url) {
        return None;
    }
    let sha256 = parse_sha256_field(bin.get("sha256")?.as_str()?)?;
    let cmd_raw = bin
        .get("cmd")
        .and_then(Value::as_str)?
        .trim()
        .trim_start_matches("./");
    if cmd_raw.is_empty()
        || cmd_raw.contains("..")
        || cmd_raw.starts_with('/')
        || cmd_raw.starts_with('\\')
    {
        return None;
    }
    let exe_name = Path::new(cmd_raw).file_name()?.to_str()?.to_owned();
    let url_path = url::Url::parse(url).map_or_else(
        |_| url.split(['?', '#']).next().unwrap_or(url).to_owned(),
        |u| u.path().to_owned(),
    );
    let lower_path = url_path.to_ascii_lowercase();
    let format = if Path::new(&lower_path)
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("zip"))
    {
        ArchiveFormat::Zip
    } else if lower_path.ends_with(".tar.gz")
        || Path::new(&lower_path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("tgz"))
    {
        ArchiveFormat::TarGz
    } else if lower_path.ends_with(".tar.bz2") || lower_path.ends_with(".tar.xz") {
        return None;
    } else {
        ArchiveFormat::Executable
    };
    Some(VerifiedRegistryArchive {
        version,
        url: url.to_owned(),
        sha256,
        executable_name: exe_name,
        format,
    })
}

pub(super) async fn install_registry_archive<F>(
    runtime_root: &Path,
    descriptor: &ExternalAgentDescriptor,
    asset: &VerifiedRegistryArchive,
    cancel: &CancellationToken,
    state: &mut ExternalAgentInstallState,
    on_update: &mut F,
) -> Result<ExternalAgentInstallState>
where
    F: FnMut(ExternalAgentInstallState) + Send,
{
    let releases_dir = runtime_root.join("releases");
    tokio::fs::create_dir_all(&releases_dir).await?;
    let release_id =
        sha256_hex(format!("{}\n{}\n{}", asset.version, asset.url, asset.sha256).as_bytes());
    let staging_path = releases_dir.join(format!("staging-{release_id}"));
    unlock_tree_if_exists(&staging_path);
    let _ = tokio::fs::remove_dir_all(&staging_path).await;
    tokio::fs::create_dir_all(&staging_path).await?;
    let mut staging = StagingGuard::new(staging_path);
    let target = releases_dir.join(&release_id);
    let archive_path = staging.path().join("download.artifact");

    let mut resp = tokio::time::timeout(
        DOWNLOAD_TIMEOUT,
        shared_http_client().get(&asset.url).send(),
    )
    .await
    .map_err(|_| AcpError::Timeout(DOWNLOAD_TIMEOUT))?
    .map_err(|err| AcpError::Transport(format!("failed to download {}: {err}", asset.url)))?
    .error_for_status()
    .map_err(|err| AcpError::Transport(format!("download error for {}: {err}", asset.url)))?;
    let total = resp.content_length();
    if let Some(len) = total
        && len > MAX_ARCHIVE_TOTAL_BYTES
    {
        return Err(AcpError::Protocol("archive exceeds size limit".to_owned()));
    }
    state.phase = ExternalAgentInstallPhase::Downloading;
    state.bytes_downloaded = Some(0);
    state.bytes_total = total;
    on_update(state.clone());

    let mut file = tokio::fs::File::create(&archive_path).await?;
    let mut downloaded = 0_u64;
    let mut last_report = 0_u64;
    let mut last_at = tokio::time::Instant::now();
    loop {
        if cancel.is_cancelled() {
            return Err(AcpError::Cancelled);
        }
        let Some(chunk) = resp
            .chunk()
            .await
            .map_err(|e| AcpError::Transport(e.to_string()))?
        else {
            break;
        };
        downloaded = downloaded
            .checked_add(chunk.len() as u64)
            .filter(|d| *d <= MAX_ARCHIVE_TOTAL_BYTES)
            .ok_or_else(|| AcpError::Protocol("archive exceeded size limit".to_owned()))?;
        file.write_all(&chunk).await?;
        if downloaded.saturating_sub(last_report) >= PROGRESS_MIN_DELTA_BYTES
            || last_at.elapsed() >= PROGRESS_MIN_INTERVAL
        {
            state.bytes_downloaded = Some(downloaded);
            on_update(state.clone());
            last_report = downloaded;
            last_at = tokio::time::Instant::now();
        }
    }
    file.flush().await?;
    drop(file);

    let verify_path = archive_path.clone();
    let expected = asset.sha256.clone();
    tokio::task::spawn_blocking(move || ExpectedDigest::Sha256(expected).verify_file(&verify_path))
        .await
        .map_err(|e| AcpError::Protocol(format!("digest task failed: {e}")))??;

    state.phase = ExternalAgentInstallPhase::Extracting;
    on_update(state.clone());
    let extract_dir = staging.path().join("unpacked");
    let exe_name = asset.executable_name.clone();
    let fmt = asset.format;
    let expected_names = descriptor.binary_names.clone();
    let (exe_abs, exe_rel) = tokio::task::spawn_blocking(move || -> Result<(PathBuf, PathBuf)> {
        let files = extract_archive(&archive_path, &extract_dir, fmt, &exe_name)?;
        let _ = fs::remove_file(&archive_path);
        let found = files
            .iter()
            .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(exe_name.as_str()))
            .or_else(|| {
                files.iter().find(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| expected_names.iter().any(|cand| cand == n))
                })
            })
            .cloned()
            .ok_or_else(|| {
                AcpError::RuntimeNotFound(format!(
                    "archive did not contain expected binary '{exe_name}'"
                ))
            })?;
        set_executable_mode(&found, true)?;
        let rel = found
            .strip_prefix(&extract_dir)
            .map_err(|e| AcpError::Protocol(e.to_string()))?
            .to_path_buf();
        Ok((found, rel))
    })
    .await
    .map_err(|e| AcpError::Protocol(format!("extract task failed: {e}")))??;

    state.phase = ExternalAgentInstallPhase::Validating;
    on_update(state.clone());
    let probed = probe_version_string(&exe_abs, PROBE_TIMEOUT)
        .await
        .map(|raw| normalize_version_banner(&raw))
        .or_else(|| Some(asset.version.clone()));
    let bin_dir_rel = exe_rel.parent().map(|p| p.to_string_lossy().into_owned());
    let extract_dir = staging.path().join("unpacked");
    commit_release(
        runtime_root,
        &releases_dir,
        staging.path(),
        &extract_dir,
        &target,
        &release_id,
        ExternalAgentInstallKind::RegistryArchive,
        probed.clone(),
        &exe_rel,
        bin_dir_rel,
        true,
    )?;
    staging.disarm();

    let final_exe = target.join(
        read_active_rel(runtime_root).unwrap_or_else(|| PathBuf::from(&asset.executable_name)),
    );
    state.phase = ExternalAgentInstallPhase::Installed;
    state.active_version = probed;
    state.active_path = Some(final_exe.display().to_string());
    state.error = None;
    state.log_tail = None;
    on_update(state.clone());
    Ok(state.clone())
}

#[cfg(test)]
pub(super) fn parse_verified_archive_for_test(
    registry: &Value,
    registry_id: &str,
    target: &str,
) -> Option<(String, String, String)> {
    let a = parse_verified_archive(registry, registry_id, target)?;
    Some((a.version, a.url, a.sha256))
}

#[cfg(test)]
pub(super) fn parse_github_release_for_test(
    release: &Value,
    exe: &str,
    os: &str,
    arch: &str,
) -> Option<(String, String, String)> {
    let a = parse_github_release_asset(release, exe, os, arch, false)?;
    Some((a.version, a.url, a.sha256))
}
