//! Isolated `npm install --prefix` installer for official external CLI packages.

use std::path::{Path, PathBuf};
use std::process::Stdio;

use escape_types::{
    ExternalAgentDescriptor, ExternalAgentInstallKind, ExternalAgentInstallPhase,
    ExternalAgentInstallState,
};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use crate::acp::archive::sha256_hex;
use crate::acp::discovery::probe_version_string;
use crate::acp::error::{AcpError, Result};

use super::http::{StagingGuard, spawn_line_pump};
use super::installer::{PROBE_TIMEOUT, commit_release};
use super::parser::{is_valid_npm_package_name, normalize_version_banner, sanitize_cli_line};
use super::profiles::now_epoch_ms;

const NPM_BIN_DIR_REL: &str = "node_modules/.bin";
const LINE_CHANNEL_CAPACITY: usize = 64;

pub(super) async fn install_npm_prefix<F>(
    runtime_root: &Path,
    descriptor: &ExternalAgentDescriptor,
    package_name: &str,
    npm_bin: &Path,
    cancel: &CancellationToken,
    state: &mut ExternalAgentInstallState,
    on_update: &mut F,
) -> Result<ExternalAgentInstallState>
where
    F: FnMut(ExternalAgentInstallState) + Send,
{
    if !is_valid_npm_package_name(package_name) {
        return Err(AcpError::InvalidParams(format!(
            "invalid npm package name '{package_name}'"
        )));
    }
    let releases_dir = runtime_root.join("releases");
    tokio::fs::create_dir_all(&releases_dir).await?;
    let stamp = now_epoch_ms();
    let release_id = sha256_hex(format!("npm\n{package_name}\n{stamp}").as_bytes());
    let staging_path = releases_dir.join(format!("staging-{release_id}"));
    let _ = tokio::fs::remove_dir_all(&staging_path).await;
    tokio::fs::create_dir_all(&staging_path).await?;
    let mut staging = StagingGuard::new(staging_path);
    let prefix_dir = staging.path().join("prefix");
    let target = releases_dir.join(&release_id);
    tokio::fs::create_dir_all(&prefix_dir).await?;

    let mut cmd = Command::new(npm_bin);
    cmd.arg("install")
        .arg("--prefix")
        .arg(&prefix_dir)
        .arg("--no-audit")
        .arg("--no-fund")
        .arg("--no-progress")
        .arg(format!("{package_name}@latest"));
    for companion in &descriptor.companion_npm_packages {
        let trimmed = companion.trim();
        if !trimmed.is_empty() {
            if !is_valid_npm_package_name(trimmed) {
                return Err(AcpError::InvalidParams(format!(
                    "invalid companion npm package name '{trimmed}'"
                )));
            }
            cmd.arg(format!("{trimmed}@latest"));
        }
    }
    cmd.stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(windows)]
    cmd.creation_flags(super::http::CREATE_NO_WINDOW);

    let mut child = cmd.spawn().map_err(|err| {
        AcpError::Io(std::io::Error::new(
            err.kind(),
            format!("failed to invoke npm ({}): {err}", npm_bin.display()),
        ))
    })?;

    let (tx, mut rx) = tokio::sync::mpsc::channel::<String>(LINE_CHANNEL_CAPACITY);
    if let Some(stdout) = child.stdout.take() {
        spawn_line_pump(stdout, tx.clone());
    }
    if let Some(stderr) = child.stderr.take() {
        spawn_line_pump(stderr, tx.clone());
    }
    drop(tx);

    let mut last_line: Option<String> = None;
    let status = loop {
        tokio::select! {
            () = cancel.cancelled() => {
                let _ = child.kill().await;
                let _ = child.wait().await;
                state.phase = ExternalAgentInstallPhase::Cancelled;
                state.error = None;
                on_update(state.clone());
                return Ok(state.clone());
            }
            maybe_line = rx.recv() => {
                if let Some(line) = maybe_line {
                    let clean = sanitize_cli_line(&line);
                    if !clean.is_empty() {
                        last_line = Some(clean.clone());
                        state.log_tail = Some(clean);
                        on_update(state.clone());
                    }
                } else {
                    break child.wait().await?;
                }
            }
        }
    };

    if !status.success() {
        let detail = last_line.unwrap_or_else(|| format!("npm exited with {status}"));
        state.phase = ExternalAgentInstallPhase::Failed;
        state.error = Some(detail.clone());
        on_update(state.clone());
        return Err(AcpError::Protocol(detail));
    }

    let bin_dir = prefix_dir.join(NPM_BIN_DIR_REL);
    let exe_abs = find_npm_bin(&bin_dir, &descriptor.binary_names).ok_or_else(|| {
        AcpError::RuntimeNotFound(format!(
            "package '{package_name}' installed but none of {:?} was found in {NPM_BIN_DIR_REL}",
            descriptor.binary_names
        ))
    })?;
    let exe_rel = exe_abs
        .strip_prefix(&prefix_dir)
        .map_err(|e| AcpError::Protocol(e.to_string()))?
        .to_path_buf();

    state.phase = ExternalAgentInstallPhase::Validating;
    on_update(state.clone());
    let probed = probe_version_string(&exe_abs, PROBE_TIMEOUT)
        .await
        .map(|raw| normalize_version_banner(&raw));
    commit_release(
        runtime_root,
        &releases_dir,
        staging.path(),
        &prefix_dir,
        &target,
        &release_id,
        ExternalAgentInstallKind::NpmPackage,
        probed.clone(),
        &exe_rel,
        Some(NPM_BIN_DIR_REL.to_owned()),
        false,
    )?;
    staging.disarm();

    let final_exe = target.join(exe_rel);
    state.phase = ExternalAgentInstallPhase::Installed;
    state.active_version = probed;
    state.active_path = Some(final_exe.display().to_string());
    state.error = None;
    state.log_tail = None;
    on_update(state.clone());
    Ok(state.clone())
}

fn find_npm_bin(bin_dir: &Path, names: &[String]) -> Option<PathBuf> {
    #[cfg(windows)]
    let exts = [".cmd", ".exe", ".bat", ""];
    #[cfg(not(windows))]
    let exts = [""];
    for name in names {
        for ext in exts {
            let candidate = bin_dir.join(format!("{name}{ext}"));
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}
