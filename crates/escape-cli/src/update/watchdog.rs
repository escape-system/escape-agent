//! Detached `escape-agent update-watchdog` helper monitoring a newly swapped
//! server process across the restart boundary and auto-rolling back if it
//! crashes or fails its health gate (`docs/36-self-update.md` §7).

use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};

use super::state::{UpdatePhase, UpdateState, load_json, save_json};
use super::swap::restore_from_backups;

const POLL_INTERVAL: Duration = Duration::from_millis(250);

/// Spawn the backup binary (already untouched) as a detached watchdog process
/// so it cannot be poisoned by a broken new release binary.
pub(crate) fn spawn_watchdog(backup_bin: &Path, state_file: &Path) -> Result<u32> {
    let mut cmd = std::process::Command::new(backup_bin);
    cmd.arg("update-watchdog")
        .arg("--state")
        .arg(state_file)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        cmd.process_group(0);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        cmd.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
    }
    let child = cmd
        .spawn()
        .with_context(|| format!("spawn update-watchdog from {}", backup_bin.display()))?;
    Ok(child.id())
}

/// Watch `state_file` until the new server reaches `resuming`/`succeeded` (exit
/// cleanly), or until `health_timeout_seconds` expires (roll back, quarantine
/// the target version, and respawn the previous release).
pub(crate) fn run_watchdog(state_file: &Path) -> Result<()> {
    let initial: Option<UpdateState> = load_json(state_file)?;
    let Some(initial) = initial else {
        return Ok(());
    };
    let timeout = Duration::from_secs(initial.health_timeout_seconds.clamp(10, 600));
    let deadline = Instant::now() + timeout;

    loop {
        let Some(current): Option<UpdateState> = load_json(state_file)? else {
            return Ok(());
        };
        if current.update_id != initial.update_id {
            return Ok(());
        }
        match current.phase {
            UpdatePhase::Resuming
            | UpdatePhase::Succeeded
            | UpdatePhase::RolledBack
            | UpdatePhase::RollingBack
            | UpdatePhase::Failed => {
                return Ok(());
            }
            _ => {}
        }
        // If the new PID already died before clearing `health_checking`, roll back immediately.
        if let Some(new_pid) = current.new_pid
            && current.old_pid != Some(new_pid)
            && !pid_alive(new_pid)
        {
            return execute_rollback(
                state_file,
                current,
                format!("new server pid {new_pid} exited before passing health gate"),
            );
        }
        if Instant::now() >= deadline {
            return execute_rollback(
                state_file,
                current,
                format!("health gate deadline ({}s) expired", timeout.as_secs()),
            );
        }
        std::thread::sleep(POLL_INTERVAL);
    }
}

pub(super) fn execute_rollback(
    state_file: &Path,
    mut state: UpdateState,
    mut reason: String,
) -> Result<()> {
    let target = state
        .to_version
        .clone()
        .unwrap_or_else(|| "unknown".to_owned());
    // Never delete WAL/SHM or overwrite the database while a server process
    // may still hold it open.
    let mut still_alive_pid = None;
    if let Some(new_pid) = state.new_pid
        && pid_alive(new_pid)
        && (state.old_pid == Some(new_pid) || !terminate_pid(new_pid))
    {
        still_alive_pid = Some(new_pid);
    } else if state.new_pid.is_none()
        && let Some(old_pid) = state.old_pid
        && pid_alive(old_pid)
    {
        still_alive_pid = Some(old_pid);
    }
    // Restore the pre-update DB snapshot only if schema version changed or the
    // database can no longer be opened cleanly, and no server PID is alive.
    let restore_db = if let Some(pid) = still_alive_pid {
        reason = format!("{reason} (skipped DB restore: server pid {pid} still alive)");
        false
    } else {
        match (
            state.db_path.as_deref(),
            state.db_backup_path.as_deref(),
            state.pre_update_user_version,
        ) {
            (Some(db), Some(bak), Some(pre)) if bak.exists() => {
                escape_store::peek_user_version(db).map_or(true, |cur| cur != pre)
            }
            _ => false,
        }
    };
    restore_from_backups(&state, restore_db)?;
    state.quarantine(&target, reason.clone(), escape_types::now_millis());
    state.phase = UpdatePhase::RollingBack;
    state.rollback_reason = Some(reason);
    state.last_error = state.rollback_reason.clone();
    state.new_pid = None;
    state.watchdog_pid = None;
    save_json(state_file, &state)?;

    if !state.supervised
        && still_alive_pid.is_none()
        && let Some(bin) = state.bin_path.as_deref()
    {
        let mut cmd = std::process::Command::new(bin);
        cmd.args(state.args_os())
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            cmd.process_group(0);
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            cmd.creation_flags(DETACHED_PROCESS);
        }
        let _ = cmd.spawn();
    }
    Ok(())
}

fn terminate_pid(pid: u32) -> bool {
    send_signal(pid, false);
    if wait_pid_exit(pid, Duration::from_secs(5)) {
        return true;
    }
    send_signal(pid, true);
    wait_pid_exit(pid, Duration::from_secs(2))
}

fn send_signal(pid: u32, force: bool) {
    #[cfg(unix)]
    {
        let sig = if force { "-KILL" } else { "-TERM" };
        let _ = std::process::Command::new("kill")
            .args([sig, &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    {
        let pid_str = pid.to_string();
        let mut cmd = std::process::Command::new("taskkill");
        if force {
            cmd.arg("/F");
        }
        let _ = cmd
            .args(["/PID", &pid_str])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

fn wait_pid_exit(pid: u32, budget: Duration) -> bool {
    let deadline = Instant::now() + budget;
    loop {
        if !pid_alive(pid) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

pub(crate) fn pid_alive(pid: u32) -> bool {
    #[cfg(unix)]
    {
        if std::path::Path::new("/proc").is_dir() {
            return std::path::Path::new(&format!("/proc/{pid}")).exists();
        }
        std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .is_ok_and(|status| status.success())
    }
    #[cfg(windows)]
    {
        std::process::Command::new("tasklist")
            .args(["/FI", &format!("PID eq {pid}"), "/NH"])
            .output()
            .is_ok_and(|out| String::from_utf8_lossy(&out.stdout).contains(&pid.to_string()))
    }
}
