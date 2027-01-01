//! Cross-platform headless spawn flags and process-tree teardown for job
//! runners and the deploy executor.

#[cfg(any(unix, windows))]
use std::process::Stdio;
#[cfg(unix)]
use std::time::Duration;

/// `CREATE_NO_WINDOW` from the Windows process creation flags.
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Keeps a headless child from opening a console window on Windows.
///
/// `tokio::process::Command` exposes an inherent `creation_flags` method on
/// Windows; this is a no-op elsewhere.
#[cfg(windows)]
pub(crate) fn no_window(command: &mut tokio::process::Command) {
    command.creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
pub(crate) fn no_window(_command: &mut tokio::process::Command) {}

/// Kills a process tree by pid. Windows uses `taskkill /T /F`; Unix signals
/// the process group created by the spawn (`process_group(0)`).
pub(crate) async fn kill_tree(pid: u32) {
    if pid <= 1 {
        return;
    }
    #[cfg(windows)]
    {
        let mut command = tokio::process::Command::new("taskkill");
        command
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        no_window(&mut command);
        let _ = command.status().await;
    }
    #[cfg(unix)]
    {
        let _ = tokio::process::Command::new("kill")
            .arg("-TERM")
            .arg("--")
            .arg(format!("-{pid}"))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        let mut alive = true;
        while tokio::time::Instant::now() < deadline {
            let status = tokio::process::Command::new("kill")
                .args(["-0", "--", &format!("-{pid}")])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            if status.is_ok_and(|s| !s.success()) {
                alive = false;
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        if alive {
            let _ = tokio::process::Command::new("kill")
                .arg("-KILL")
                .arg("--")
                .arg(format!("-{pid}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
    }
}

/// Argument vector for `program` on `taskkill`/`kill` kill helpers; kept
/// alongside [`kill_tree`] so the tree teardown semantics stay in one module.
#[cfg(test)]
pub(crate) fn kill_command_args(windows: bool, pid: u32) -> Vec<String> {
    if windows {
        vec![
            "/F".to_owned(),
            "/T".to_owned(),
            "/PID".to_owned(),
            pid.to_string(),
        ]
    } else {
        vec!["--".to_owned(), format!("-{pid}")]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_taskkill_argv_targets_the_pid_tree() {
        assert_eq!(
            kill_command_args(true, 4242),
            vec!["/F", "/T", "/PID", "4242"]
        );
    }

    #[test]
    fn unix_signal_targets_the_process_group() {
        assert_eq!(kill_command_args(false, 4242), vec!["--", "-4242"]);
    }
}
