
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
#[path = "../install_tests/mod.rs"]
mod tests;
