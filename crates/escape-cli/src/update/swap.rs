//! Safe archive extraction, `--version` validation, same-FS atomic binary +
//! `web/dist` swap (Linux + Windows `.exe.old`), rollback, and backup pruning.

use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use escape_antigravity::acp::archive::{ArchiveFormat, extract_archive};

use super::state::UpdateState;

const VERSION_CHECK_TIMEOUT: Duration = Duration::from_secs(15);
const VERSION_PIPE_CAPTURE_BYTES: u64 = 64 * 1024;

#[derive(Debug, Clone)]
pub(crate) struct StagedRelease {
    pub(crate) binary: PathBuf,
    pub(crate) web_dist: PathBuf,
}

#[derive(Debug, Clone)]
pub(crate) struct SwapBackups {
    pub(crate) bin_backup: PathBuf,
    pub(crate) web_dist_backup: Option<PathBuf>,
    pub(crate) web_dist_updated: bool,
}

pub(crate) fn extract_and_locate(
    archive_path: &Path,
    extract_dir: &Path,
    format: ArchiveFormat,
    expected_version: &str,
) -> Result<StagedRelease> {
    if extract_dir.exists() {
        let _ = fs::remove_dir_all(extract_dir);
    }
    let exe_name = if cfg!(windows) {
        "escape-agent.exe"
    } else {
        "escape-agent"
    };
    extract_archive(archive_path, extract_dir, format, exe_name)
        .map_err(|err| anyhow::anyhow!("extract release archive failed: {err}"))?;
    let binary = find_file(extract_dir, exe_name)
        .with_context(|| format!("archive missing `{exe_name}` binary"))?;
    let web_index = find_web_index(extract_dir).context("archive missing `web/dist/index.html`")?;
    let web_dist = web_index
        .parent()
        .context("invalid web/dist/index.html path")?
        .to_path_buf();
    set_executable(&binary)?;
    let expected_clean = expected_version.trim().trim_start_matches('v');
    if expected_clean != "skip-check" {
        verify_binary_version(&binary, expected_clean)?;
    }
    Ok(StagedRelease { binary, web_dist })
}

#[cfg(unix)]
fn set_executable(path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mut perms = fs::metadata(path)?.permissions();
    perms.set_mode(0o755);
    fs::set_permissions(path, perms)?;
    Ok(())
}

#[cfg(not(unix))]
#[expect(
    clippy::unnecessary_wraps,
    reason = "matches the Unix set_executable Result signature"
)]
fn set_executable(_path: &Path) -> Result<()> {
    Ok(())
}

fn spawn_pipe_drainer<R: std::io::Read + Send + 'static>(
    mut pipe: R,
) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut captured = Vec::new();
        let _ = pipe
            .by_ref()
            .take(VERSION_PIPE_CAPTURE_BYTES)
            .read_to_end(&mut captured);
        let _ = std::io::copy(&mut pipe, &mut std::io::sink());
        captured
    })
}

pub(crate) fn verify_binary_version(binary: &Path, expected_version: &str) -> Result<()> {
    let mut cmd = std::process::Command::new(binary);
    cmd.arg("--version")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .with_context(|| format!("spawn staged binary {} --version", binary.display()))?;
    // Drain both pipes concurrently so verbose stdout/stderr cannot fill the
    // OS pipe buffer and deadlock `try_wait`.
    let stdout_reader = child.stdout.take().map(spawn_pipe_drainer);
    let stderr_reader = child.stderr.take().map(spawn_pipe_drainer);
    let deadline = std::time::Instant::now() + VERSION_CHECK_TIMEOUT;
    loop {
        if let Some(status) = child.try_wait().context("poll staged binary")? {
            let stdout = stdout_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            let stderr = stderr_reader
                .and_then(|handle| handle.join().ok())
                .unwrap_or_default();
            if !status.success() {
                let err_text = String::from_utf8_lossy(&stderr);
                let err_trimmed = err_text.trim();
                if err_trimmed.is_empty() {
                    bail!("staged binary `--version` exited with {status}");
                }
                bail!("staged binary `--version` exited with {status}: {err_trimmed}");
            }
            let got = String::from_utf8_lossy(&stdout).trim().to_owned();
            let want = format!("escape-agent {expected_version}");
            if got != want {
                bail!("staged binary reported `{got}`, expected `{want}`");
            }
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            bail!("staged binary `--version` timed out");
        }
        std::thread::sleep(Duration::from_millis(25));
    }
}

/// Resolve the true target binary file (following symlinks so atomic swaps
/// update the real installed binary).
pub(crate) fn resolve_target_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("resolve current executable")?;
    Ok(fs::canonicalize(&exe).unwrap_or(exe))
}

/// Perform same-filesystem staged atomic swap of binary + optional `web/dist`.
pub(crate) fn atomic_swap(
    bin_path: &Path,
    web_dist_path: Option<&Path>,
    staged: &StagedRelease,
    ts: &str,
) -> Result<SwapBackups> {
    let bin_parent = bin_path
        .parent()
        .with_context(|| format!("binary path {} has no parent", bin_path.display()))?;
    let bin_new = bin_parent.join(format!(
        "{}.new-{ts}",
        bin_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("escape-agent")
    ));
    let bin_backup = bin_parent.join(format!(
        "{}.bak-{ts}",
        bin_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("escape-agent")
    ));
    fs::copy(&staged.binary, &bin_new)
        .with_context(|| format!("stage {} -> {}", staged.binary.display(), bin_new.display()))?;
    set_executable(&bin_new)?;
    fs::copy(bin_path, &bin_backup)
        .with_context(|| format!("backup {} -> {}", bin_path.display(), bin_backup.display()))?;
    set_executable(&bin_backup)?;

    #[cfg(windows)]
    {
        let old = bin_parent.join(format!(
            "{}.old-{ts}",
            bin_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("escape-agent.exe")
        ));
        fs::rename(bin_path, &old).with_context(|| {
            format!(
                "move running exe {} -> {}",
                bin_path.display(),
                old.display()
            )
        })?;
        if let Err(err) = fs::rename(&bin_new, bin_path) {
            let _ = fs::rename(&old, bin_path);
            return Err(err).context("move new exe into place");
        }
    }
    #[cfg(not(windows))]
    {
        fs::rename(&bin_new, bin_path).with_context(|| {
            format!(
                "atomic rename {} -> {}",
                bin_new.display(),
                bin_path.display()
            )
        })?;
    }

    let mut web_dist_backup = None;
    let mut web_dist_updated = false;
    if let Some(target_web) = web_dist_path {
        match swap_dir(target_web, &staged.web_dist, ts) {
            Ok(backup) => {
                web_dist_backup = Some(backup);
                web_dist_updated = true;
            }
            Err(err) => {
                // Roll back binary immediately if UI swap failed.
                let _ = restore_file(&bin_backup, bin_path);
                return Err(err);
            }
        }
    }

    Ok(SwapBackups {
        bin_backup,
        web_dist_backup,
        web_dist_updated,
    })
}

fn swap_dir(target: &Path, staged: &Path, ts: &str) -> Result<PathBuf> {
    let parent = target
        .parent()
        .with_context(|| format!("web_dist {} has no parent", target.display()))?;
    fs::create_dir_all(parent)?;
    let name = target
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("dist");
    let new_dir = parent.join(format!("{name}.new-{ts}"));
    let bak_dir = parent.join(format!("{name}.bak-{ts}"));
    if new_dir.exists() {
        let _ = fs::remove_dir_all(&new_dir);
    }
    copy_dir_recursive(staged, &new_dir)?;
    if target.exists() {
        fs::rename(target, &bak_dir)
            .with_context(|| format!("backup dir {} -> {}", target.display(), bak_dir.display()))?;
    }
    if let Err(err) = fs::rename(&new_dir, target) {
        if bak_dir.exists() {
            let _ = fs::rename(&bak_dir, target);
        }
        return Err(err)
            .with_context(|| format!("swap dir {} -> {}", new_dir.display(), target.display()));
    }
    Ok(bak_dir)
}

pub(crate) fn restore_from_backups(state: &UpdateState, restore_db: bool) -> Result<()> {
    let bin_path = state
        .bin_path
        .as_deref()
        .context("missing bin_path in update state")?;
    let bin_backup = state
        .bin_backup_path
        .as_deref()
        .context("missing bin_backup_path in update state")?;
    restore_file(bin_backup, bin_path)?;

    if let (Some(web_target), Some(web_backup)) = (
        state.web_dist_path.as_deref(),
        state.web_dist_backup_path.as_deref(),
    ) && web_backup.exists()
    {
        let tmp_old = web_target.with_file_name(format!(
            "{}.failed-{}",
            web_target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("dist"),
            escape_types::now_millis()
        ));
        if web_target.exists() {
            fs::rename(web_target, &tmp_old)?;
        }
        if let Err(err) = fs::rename(web_backup, web_target) {
            if tmp_old.exists() {
                let _ = fs::rename(&tmp_old, web_target);
            }
            return Err(err).context("restore web_dist backup");
        }
        let _ = fs::remove_dir_all(&tmp_old);
    }

    if restore_db
        && let (Some(db_path), Some(db_backup)) =
            (state.db_path.as_deref(), state.db_backup_path.as_deref())
        && db_backup.exists()
    {
        // Remove stale WAL/SHM before replacing the database snapshot.
        let _ = fs::remove_file(format!("{}-wal", db_path.display()));
        let _ = fs::remove_file(format!("{}-shm", db_path.display()));
        restore_file(db_backup, db_path)?;
    }
    Ok(())
}

fn restore_file(backup: &Path, target: &Path) -> Result<()> {
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        "{}.restore-{}",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("binary"),
        escape_types::now_millis()
    ));
    fs::copy(backup, &tmp)
        .with_context(|| format!("copy backup {} -> {}", backup.display(), tmp.display()))?;
    set_executable(&tmp)?;
    #[cfg(windows)]
    if target.exists() {
        let old = parent.join(format!(
            "{}.old-rb-{}",
            target
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("escape-agent.exe"),
            escape_types::now_millis()
        ));
        let _ = fs::rename(target, &old);
    }
    fs::rename(&tmp, target)
        .with_context(|| format!("restore {} -> {}", tmp.display(), target.display()))?;
    Ok(())
}

pub(crate) fn cleanup_old_binaries(bin_path: &Path) {
    let Some(parent) = bin_path.parent() else {
        return;
    };
    let prefix = format!(
        "{}.old-",
        bin_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("escape-agent")
    );
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if name.to_string_lossy().starts_with(&prefix) {
            let _ = fs::remove_file(entry.path());
        }
    }
}

pub(crate) fn prune_backups(target: &Path, keep: usize) {
    let Some(parent) = target.parent() else {
        return;
    };
    let prefix = format!(
        "{}.bak-",
        target
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("escape-agent")
    );
    let Ok(entries) = fs::read_dir(parent) else {
        return;
    };
    let mut matched: Vec<PathBuf> = entries
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with(&prefix))
        })
        .collect();
    matched.sort();
    while matched.len() > keep.max(1) {
        let oldest = matched.remove(0);
        if oldest.is_dir() {
            let _ = fs::remove_dir_all(&oldest);
        } else {
            let _ = fs::remove_file(&oldest);
        }
    }
}

fn find_file(root: &Path, target_name: &str) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some(target_name) {
                return Some(path);
            }
        }
    }
    None
}

fn find_web_index(root: &Path) -> Option<PathBuf> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.file_name().and_then(|n| n.to_str()) == Some("index.html")
                && path
                    .parent()
                    .and_then(|p| p.file_name())
                    .and_then(|n| n.to_str())
                    == Some("dist")
            {
                return Some(path);
            }
        }
    }
    None
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<()> {
    fs::create_dir_all(dst)?;
    for entry in fs::read_dir(src)? {
        let entry = entry?;
        let from = entry.path();
        let to = dst.join(entry.file_name());
        if from.is_dir() {
            copy_dir_recursive(&from, &to)?;
        } else {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}
