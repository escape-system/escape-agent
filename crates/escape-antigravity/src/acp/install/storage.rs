use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::super::archive::ExpectedDigest;
use super::super::discovery::{
    AntigravityRuntime, RuntimeDiscovery, RuntimeVersion, managed_child_env,
};
use super::super::error::{AcpError, Result};
use super::super::process::RuntimeProcess;
use super::super::session::{AcpClient, AcpClientOptions};
use super::{ACTIVE_FILE, OFFICIAL_AGENT_NAME, ReleaseAsset, VALIDATE_TIMEOUT};

const RECORD_FILE: &str = ".install-complete.json";

#[derive(Debug, Serialize, Deserialize)]
struct ActiveReleaseRecord {
    release_id: String,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct InstalledReleaseRecord {
    pub release_id: String,
    pub version: String,
    pub executable_rel: String,
}

pub(super) fn verify_asset_digest(path: &Path, asset: &ReleaseAsset) -> Result<()> {
    if let Some(sha512) = &asset.sha512 {
        ExpectedDigest::Sha512(sha512.clone()).verify_file(path)?;
    }
    if let Some(sha256) = &asset.sha256 {
        ExpectedDigest::Sha256(sha256.clone()).verify_file(path)?;
    }
    if asset.sha512.is_none() && asset.sha256.is_none() {
        return Err(AcpError::Protocol(
            "refusing to install unverified ACP asset without SHA-512 or SHA-256 digest".to_owned(),
        ));
    }
    Ok(())
}

pub(super) fn find_executable(extracted: &[PathBuf], expected_name: &str) -> Result<PathBuf> {
    extracted
        .iter()
        .find(|p| p.file_name().and_then(|n| n.to_str()) == Some(expected_name))
        .or_else(|| {
            extracted.iter().find(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| matches!(n, "agy" | "antigravity" | "agy.exe"))
            })
        })
        .cloned()
        .ok_or_else(|| {
            AcpError::RuntimeNotFound(format!(
                "archive did not contain expected binary '{expected_name}'"
            ))
        })
}

pub(super) async fn validate_installed_executable(
    exe_path: &Path,
    expected_version: &str,
    validate_cwd: &Path,
    extra_env: &BTreeMap<String, String>,
) -> Result<()> {
    let min_expected = RuntimeVersion::parse(expected_version).ok_or_else(|| {
        AcpError::Protocol(format!("invalid release version '{expected_version}'"))
    })?;
    let runtime: AntigravityRuntime = tokio::time::timeout(
        VALIDATE_TIMEOUT,
        RuntimeDiscovery {
            configured: Some(exe_path.to_path_buf()),
            managed: None,
            minimum: Some(min_expected),
        }
        .resolve(),
    )
    .await
    .map_err(|_| AcpError::Timeout(VALIDATE_TIMEOUT))??;
    if runtime.version < min_expected {
        return Err(AcpError::RuntimeTooOld {
            found: runtime.version,
            minimum: min_expected,
        });
    }

    let mut env_pairs = managed_child_env(std::env::var("NO_PROXY").ok().as_deref());
    for (k, v) in extra_env {
        env_pairs.push((k.clone(), v.clone()));
    }
    let process = RuntimeProcess::spawn(&runtime, validate_cwd, &env_pairs)?;
    let client = AcpClient::connect_with_options(
        process,
        Arc::new(super::super::client::DenyAllClient),
        VALIDATE_TIMEOUT,
        AcpClientOptions {
            read_text_file: false,
            write_text_file: false,
            terminal: false,
            auth_terminal: false,
            auth_url_tx: None,
        },
    )
    .await?;

    let init = client.initialize_response();
    let name_ok =
        init.agent_info.as_ref().map(|info| info.name.as_str()) == Some(OFFICIAL_AGENT_NAME);
    client.shutdown().await;
    if !name_ok {
        return Err(AcpError::Protocol(format!(
            "downloaded runtime did not identify as '{OFFICIAL_AGENT_NAME}'"
        )));
    }
    Ok(())
}

pub(super) fn read_active_managed(managed_dir: &Path) -> Option<(PathBuf, String)> {
    let active_bytes = fs::read(managed_dir.join(ACTIVE_FILE)).ok()?;
    let active: ActiveReleaseRecord = serde_json::from_slice(&active_bytes).ok()?;
    if active.release_id.len() != 64 || !active.release_id.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let rel_dir = managed_dir.join("releases").join(&active.release_id);
    let record_bytes = fs::read(rel_dir.join(RECORD_FILE)).ok()?;
    let record: InstalledReleaseRecord = serde_json::from_slice(&record_bytes).ok()?;
    if record.release_id != active.release_id {
        return None;
    }
    let exe_path = super::super::archive::safe_dest_path(&rel_dir, &record.executable_rel).ok()?;
    let canon_root = fs::canonicalize(&rel_dir).ok()?;
    let canon_exe = fs::canonicalize(&exe_path).ok()?;
    if !canon_exe.starts_with(&canon_root) {
        return None;
    }
    let meta = fs::symlink_metadata(&exe_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    Some((exe_path, record.version))
}

pub(super) fn write_install_record(dir: &Path, record: &InstalledReleaseRecord) -> Result<()> {
    let payload = serde_json::to_vec_pretty(record)?;
    crate::storage::write_private_atomic(&dir.join(RECORD_FILE), &payload)?;
    Ok(())
}

pub(super) fn write_active_record(managed_dir: &Path, release_id: &str) -> Result<()> {
    let target = managed_dir.join(ACTIVE_FILE);
    let payload = serde_json::to_vec_pretty(&ActiveReleaseRecord {
        release_id: release_id.to_owned(),
    })?;
    crate::storage::write_private_atomic(&target, &payload)?;
    Ok(())
}

pub(super) fn cleanup_old_releases(releases_dir: &Path, keep_id: &str) {
    let Ok(entries) = fs::read_dir(releases_dir) else {
        return;
    };
    for entry in entries.filter_map(std::result::Result::ok) {
        let name = entry.file_name();
        if name.to_string_lossy() != keep_id {
            let path = entry.path();
            unlock_tree_if_exists(&path);
            if let Err(error) = fs::remove_dir_all(&path) {
                tracing::warn!(
                    path = %path.display(),
                    %error,
                    "could not remove old Antigravity release directory"
                );
            }
        }
    }
}

/// Marks a managed release tree read-only on Unix (`0o555` dirs / `0o444` files).
///
/// Windows has no POSIX read-only directory bit; this is a documented no-op there
/// (a running `agy.exe` locks itself and is reported through uninstall/upgrade
/// errors instead).
#[cfg_attr(not(unix), allow(unused_variables, clippy::unnecessary_wraps))]
pub(in crate::acp) fn lock_tree_readonly(root: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.filter_map(std::result::Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    lock_tree_readonly(&path)?;
                } else if let Ok(meta) = fs::symlink_metadata(&path) {
                    let exec = (meta.permissions().mode() & 0o111) != 0;
                    let mode = if exec { 0o555 } else { 0o444 };
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(mode));
                }
            }
        }
        fs::set_permissions(root, fs::Permissions::from_mode(0o555))?;
    }
    Ok(())
}

/// Restores writable permissions on a managed release tree on Unix.
///
/// No-op on Windows for the same reason as [`lock_tree_readonly`].
#[cfg_attr(not(unix), allow(unused_variables))]
pub(in crate::acp) fn unlock_tree_if_exists(root: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if !root.exists() {
            return;
        }
        let _ = fs::set_permissions(root, fs::Permissions::from_mode(0o755));
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.filter_map(std::result::Result::ok) {
                let path = entry.path();
                if path.is_dir() {
                    unlock_tree_if_exists(&path);
                } else {
                    let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o644));
                }
            }
        }
    }
}
