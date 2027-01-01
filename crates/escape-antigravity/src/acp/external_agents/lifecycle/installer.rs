//! Managed installation coordinator for non-Antigravity external CLI runtimes.
//!
//! Dispatches to verified ACP Registry binary archives first (HTTPS + mandatory
//! SHA-256 digest), then isolated `npm install --prefix` when configured and
//! available. Never executes `curl | sh` or unverified remote scripts.

use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use escape_types::{
    ExternalAgentDescriptor, ExternalAgentInstallKind, ExternalAgentInstallPhase,
    ExternalAgentInstallState,
};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::acp::archive::safe_dest_path;
use crate::acp::discovery::which;
use crate::acp::error::{AcpError, Result};
use crate::acp::install::{available_disk_bytes, lock_tree_readonly, unlock_tree_if_exists};

use super::npm_install::install_npm_prefix;
use super::profiles::{ensure_private_dir, validate_safe_id};
use super::registry_install::{
    fetch_verified_github_release_archive, fetch_verified_registry_archive,
    install_registry_archive,
};

const ACTIVE_FILE: &str = "active.json";
const RECORD_FILE: &str = ".install-complete.json";
pub(super) const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const MIN_FREE_BYTES: u64 = 350 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
struct ActiveRecord {
    release_id: String,
    strategy: ExternalAgentInstallKind,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct InstalledRecord {
    pub(super) release_id: String,
    pub(super) version: Option<String>,
    pub(super) strategy: ExternalAgentInstallKind,
    pub(super) executable_rel: String,
    pub(super) bin_dir_rel: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct ManagedBinaryInfo {
    pub(super) executable: PathBuf,
    pub(super) bin_dir: PathBuf,
    pub(super) version: Option<String>,
    pub(super) strategy: ExternalAgentInstallKind,
}

pub(super) fn agent_runtime_dir(managed_root: &Path, agent_id: &str) -> PathBuf {
    managed_root.join("runtimes").join(agent_id)
}

pub(super) fn resolve_npm_binary(override_bin: Option<&Path>) -> Option<PathBuf> {
    if let Some(bin) = override_bin {
        return bin.is_file().then(|| bin.to_path_buf());
    }
    which("npm")
}

pub(super) fn inspect_support(
    descriptor: &ExternalAgentDescriptor,
    npm_available: bool,
) -> (ExternalAgentInstallKind, bool, Option<String>) {
    let strategy = descriptor
        .install_strategy
        .unwrap_or(ExternalAgentInstallKind::Manual);
    match strategy {
        ExternalAgentInstallKind::ManagedBinary => (strategy, true, None),
        ExternalAgentInstallKind::NpmPackage => {
            if descriptor.npm_package.is_some() {
                if npm_available {
                    (ExternalAgentInstallKind::NpmPackage, true, None)
                } else if descriptor.registry_id.is_some()
                    || descriptor.github_release_repo.is_some()
                {
                    (
                        ExternalAgentInstallKind::RegistryArchive,
                        true,
                        Some(
                            "npm was not found on PATH; managed install will try verified binary archives only."
                                .to_owned(),
                        ),
                    )
                } else {
                    (
                        ExternalAgentInstallKind::NpmPackage,
                        false,
                        Some(
                            "Node.js / npm was not found on PATH. Install npm or run the official command manually."
                                .to_owned(),
                        ),
                    )
                }
            } else {
                (
                    ExternalAgentInstallKind::Manual,
                    false,
                    Some("No official npm package is configured for this agent.".to_owned()),
                )
            }
        }
        ExternalAgentInstallKind::RegistryArchive => {
            if descriptor.registry_id.is_some() || descriptor.github_release_repo.is_some() {
                (ExternalAgentInstallKind::RegistryArchive, true, None)
            } else {
                (
                    ExternalAgentInstallKind::Manual,
                    false,
                    Some("No automated install source is configured for this agent.".to_owned()),
                )
            }
        }
        ExternalAgentInstallKind::Manual => (
            ExternalAgentInstallKind::Manual,
            false,
            Some("Automatic installation is not available for this agent.".to_owned()),
        ),
    }
}

pub(super) fn read_active_managed(
    managed_root: &Path,
    agent_id: &str,
) -> Option<ManagedBinaryInfo> {
    if validate_safe_id(agent_id, "agent").is_err() {
        return None;
    }
    let root = agent_runtime_dir(managed_root, agent_id);
    let active_bytes = fs::read(root.join(ACTIVE_FILE)).ok()?;
    let active: ActiveRecord = serde_json::from_slice(&active_bytes).ok()?;
    if active.release_id.len() != 64 || !active.release_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let rel_dir = root.join("releases").join(&active.release_id);
    let rec_bytes = fs::read(rel_dir.join(RECORD_FILE)).ok()?;
    let record: InstalledRecord = serde_json::from_slice(&rec_bytes).ok()?;
    if record.release_id != active.release_id {
        return None;
    }
    let exe = safe_dest_path(&rel_dir, &record.executable_rel).ok()?;
    let canon_root = fs::canonicalize(&rel_dir).ok()?;
    let canon_exe = fs::canonicalize(&exe).ok()?;
    if !canon_exe.starts_with(&canon_root) || !exe.is_file() {
        return None;
    }
    let bin_dir = record
        .bin_dir_rel
        .as_deref()
        .and_then(|rel| safe_dest_path(&rel_dir, rel).ok())
        .filter(|p| p.is_dir())
        .or_else(|| exe.parent().map(Path::to_path_buf))?;
    Some(ManagedBinaryInfo {
        executable: exe,
        bin_dir,
        version: record.version,
        strategy: record.strategy,
    })
}

pub(super) fn state_from_cached(
    descriptor: &ExternalAgentDescriptor,
    active: Option<&ManagedBinaryInfo>,
    npm_available: bool,
) -> ExternalAgentInstallState {
    let (strategy, supported, unsupported_reason) = inspect_support(descriptor, npm_available);
    if let Some(active) = active {
        return ExternalAgentInstallState {
            phase: ExternalAgentInstallPhase::Installed,
            supported,
            strategy: active.strategy,
            active_version: active.version.clone(),
            active_path: Some(active.executable.display().to_string()),
            latest_version: None,
            bytes_downloaded: None,
            bytes_total: None,
            error: None,
            unsupported_reason,
            log_tail: None,
        };
    }
    ExternalAgentInstallState {
        phase: ExternalAgentInstallPhase::Idle,
        supported,
        strategy,
        active_version: None,
        active_path: None,
        latest_version: None,
        bytes_downloaded: None,
        bytes_total: None,
        error: None,
        unsupported_reason,
        log_tail: None,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn run_managed_install<F>(
    managed_root: PathBuf,
    descriptor: ExternalAgentDescriptor,
    registry_url: String,
    npm_override: Option<PathBuf>,
    npm_available: bool,
    min_free_bytes: u64,
    cancel: CancellationToken,
    mut on_update: F,
) -> Result<ExternalAgentInstallState>
where
    F: FnMut(ExternalAgentInstallState) + Send,
{
    validate_safe_id(&descriptor.id, "agent")?;
    let (strategy, supported, unsupported_reason) = inspect_support(&descriptor, npm_available);
    let mut state = ExternalAgentInstallState {
        phase: ExternalAgentInstallPhase::Checking,
        supported,
        strategy,
        active_version: None,
        active_path: None,
        latest_version: None,
        bytes_downloaded: None,
        bytes_total: None,
        error: None,
        unsupported_reason: unsupported_reason.clone(),
        log_tail: None,
    };
    on_update(state.clone());

    let runtime_root = agent_runtime_dir(&managed_root, &descriptor.id);
    ensure_private_dir(&runtime_root)?;
    if let Some(free) = available_disk_bytes(&runtime_root).await
        && free < min_free_bytes
    {
        let err = format!(
            "Insufficient disk space (need {} MiB free, have {} MiB).",
            min_free_bytes / (1024 * 1024),
            free / (1024 * 1024)
        );
        state.phase = ExternalAgentInstallPhase::Failed;
        state.error = Some(err.clone());
        on_update(state);
        return Err(AcpError::Protocol(err));
    }

    let mut registry_err: Option<String> = None;
    if let Some(reg_id) = descriptor.registry_id.as_deref() {
        match fetch_verified_registry_archive(&registry_url, reg_id).await {
            Ok(Some(asset)) => {
                state.strategy = ExternalAgentInstallKind::RegistryArchive;
                state.latest_version = Some(asset.version.clone());
                on_update(state.clone());
                match install_registry_archive(
                    &runtime_root,
                    &descriptor,
                    &asset,
                    &cancel,
                    &mut state,
                    &mut on_update,
                )
                .await
                {
                    Ok(done) => return Ok(done),
                    Err(AcpError::Cancelled) => {
                        state.phase = ExternalAgentInstallPhase::Cancelled;
                        state.error = None;
                        on_update(state.clone());
                        return Ok(state);
                    }
                    Err(err) => registry_err = Some(err.to_string()),
                }
            }
            Ok(None) => {
                registry_err = Some(format!(
                    "ACP Registry has no SHA-256-verified binary for '{reg_id}' on this platform."
                ));
            }
            Err(err) => registry_err = Some(err.to_string()),
        }
    }

    if let Some(repo) = descriptor.github_release_repo.as_deref() {
        match fetch_verified_github_release_archive(repo, &descriptor).await {
            Ok(Some(asset)) => {
                state.strategy = ExternalAgentInstallKind::RegistryArchive;
                state.latest_version = Some(asset.version.clone());
                on_update(state.clone());
                match install_registry_archive(
                    &runtime_root,
                    &descriptor,
                    &asset,
                    &cancel,
                    &mut state,
                    &mut on_update,
                )
                .await
                {
                    Ok(done) => return Ok(done),
                    Err(AcpError::Cancelled) => {
                        state.phase = ExternalAgentInstallPhase::Cancelled;
                        state.error = None;
                        on_update(state.clone());
                        return Ok(state);
                    }
                    Err(err) => registry_err = Some(err.to_string()),
                }
            }
            Ok(None) => {
                if registry_err.is_none() {
                    registry_err = Some(format!(
                        "GitHub release '{repo}' has no SHA-256-verified .tar.gz/.zip asset for this platform."
                    ));
                }
            }
            Err(err) => {
                if registry_err.is_none() {
                    registry_err = Some(err.to_string());
                }
            }
        }
    }

    if let Some(pkg) = descriptor.npm_package.as_deref()
        && let Some(npm_bin) = resolve_npm_binary(npm_override.as_deref())
    {
        state.strategy = ExternalAgentInstallKind::NpmPackage;
        state.phase = ExternalAgentInstallPhase::Installing;
        state.bytes_downloaded = None;
        state.bytes_total = None;
        state.log_tail = Some(format!("Installing {pkg} into isolated managed directory…"));
        on_update(state.clone());
        return install_npm_prefix(
            &runtime_root,
            &descriptor,
            pkg,
            &npm_bin,
            &cancel,
            &mut state,
            &mut on_update,
        )
        .await;
    }

    let manual_hint = descriptor
        .install_command
        .as_deref()
        .or(descriptor.install_hint.as_deref())
        .map_or_else(String::new, |cmd| format!(" Run manually: {cmd}"));
    let reason = registry_err.or(unsupported_reason).unwrap_or_else(|| {
        "No verified automated installer is available for this agent.".to_owned()
    });
    let message = format!("{reason}{manual_hint}");
    state.phase = ExternalAgentInstallPhase::Failed;
    state.error = Some(message.clone());
    on_update(state);
    Err(AcpError::Protocol(message))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn commit_release(
    runtime_root: &Path,
    releases_dir: &Path,
    staging: &Path,
    payload_dir: &Path,
    target: &Path,
    release_id: &str,
    strategy: ExternalAgentInstallKind,
    version: Option<String>,
    executable_rel: &Path,
    bin_dir_rel: Option<String>,
    readonly_lock: bool,
) -> Result<()> {
    let rec = InstalledRecord {
        release_id: release_id.to_owned(),
        version,
        strategy,
        executable_rel: executable_rel.to_string_lossy().into_owned(),
        bin_dir_rel,
    };
    let rec_bytes = serde_json::to_vec_pretty(&rec)?;
    crate::storage::write_private_atomic(&payload_dir.join(RECORD_FILE), &rec_bytes)?;
    unlock_tree_if_exists(target);
    if target.exists() {
        fs::remove_dir_all(target)?;
    }
    fs::rename(payload_dir, target)?;
    let _ = fs::remove_dir_all(staging);
    if readonly_lock {
        lock_tree_readonly(target)?;
    }
    let active_bytes = serde_json::to_vec_pretty(&ActiveRecord {
        release_id: release_id.to_owned(),
        strategy,
    })?;
    crate::storage::write_private_atomic(&runtime_root.join(ACTIVE_FILE), &active_bytes)?;
    if let Ok(entries) = fs::read_dir(releases_dir) {
        for entry in entries.filter_map(std::result::Result::ok) {
            if entry.file_name().to_string_lossy() != release_id {
                let p = entry.path();
                unlock_tree_if_exists(&p);
                let _ = fs::remove_dir_all(&p);
            }
        }
    }
    Ok(())
}

pub(super) fn read_active_rel(runtime_root: &Path) -> Option<PathBuf> {
    let active: ActiveRecord =
        serde_json::from_slice(&fs::read(runtime_root.join(ACTIVE_FILE)).ok()?).ok()?;
    let rec: InstalledRecord = serde_json::from_slice(
        &fs::read(
            runtime_root
                .join("releases")
                .join(active.release_id)
                .join(RECORD_FILE),
        )
        .ok()?,
    )
    .ok()?;
    Some(PathBuf::from(rec.executable_rel))
}

pub(super) async fn uninstall_managed(
    managed_root: &Path,
    descriptor: &ExternalAgentDescriptor,
    npm_available: bool,
) -> Result<ExternalAgentInstallState> {
    validate_safe_id(&descriptor.id, "agent")?;
    let runtime_root = agent_runtime_dir(managed_root, &descriptor.id);
    let releases = runtime_root.join("releases");
    unlock_tree_if_exists(&releases);
    if tokio::fs::try_exists(&releases).await.unwrap_or(false) {
        tokio::fs::remove_dir_all(&releases).await?;
    }
    let active = runtime_root.join(ACTIVE_FILE);
    if tokio::fs::try_exists(&active).await.unwrap_or(false) {
        tokio::fs::remove_file(&active).await?;
    }
    Ok(state_from_cached(descriptor, None, npm_available))
}

pub(super) fn default_min_free_bytes() -> u64 {
    MIN_FREE_BYTES
}
