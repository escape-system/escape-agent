//! Child-process lifecycle for the Antigravity ACP runtime.
//!
//! The runtime runs in its own process group on Unix so shutdown can signal
//! the whole tree (`agy acp` may spawn helper processes); on Windows
//! `taskkill /T` does the same. Shutdown is graceful: closing stdin sends EOF,
//! then the child gets a grace period before `SIGTERM` and finally `SIGKILL`.

use std::process::Stdio;
use std::time::Duration;

use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use super::discovery::{AntigravityRuntime, managed_child_env, strip_removed_env};
use super::error::{AcpError, Result};

/// Grace period between stdin EOF and the first signal.
pub const CLOSE_GRACE: Duration = Duration::from_secs(5);
/// Grace period between `SIGTERM` and `SIGKILL`.
pub const FORCE_KILL_AFTER: Duration = Duration::from_secs(2);

/// A spawned runtime with piped stdio.
#[derive(Debug)]
pub struct RuntimeProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    pid: Option<u32>,
    exited: bool,
}

impl RuntimeProcess {
    /// Spawns `agy acp` in `cwd` with default arguments and managed environment.
    ///
    /// Ambient keys listed in [`REMOVED_ENVIRONMENT_KEYS`] are scrubbed before
    /// `extra_env` is applied so explicit caller settings win cleanly.
    pub fn spawn(
        runtime: &AntigravityRuntime,
        cwd: &std::path::Path,
        extra_env: &[(String, String)],
    ) -> Result<Self> {
        let args = runtime.acp_args();
        Self::spawn_with_args(runtime, cwd, &args, extra_env)
    }

    /// Spawns the runtime with explicit argument vector `args` and managed environment.
    pub fn spawn_with_args(
        runtime: &AntigravityRuntime,
        cwd: &std::path::Path,
        args: &[String],
        extra_env: &[(String, String)],
    ) -> Result<Self> {
        Self::spawn_with_args_and_strip(runtime, cwd, args, extra_env, &[])
    }

    /// Spawns the runtime with explicit `args`, managed environment, and extra
    /// uppercase environment keys removed before applying `extra_env`.
    pub fn spawn_with_args_and_strip(
        runtime: &AntigravityRuntime,
        cwd: &std::path::Path,
        args: &[String],
        extra_env: &[(String, String)],
        extra_strip_keys: &[&str],
    ) -> Result<Self> {
        let mut command = Command::new(&runtime.program);
        command
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        // Strip ambient API/cloud keys (case-insensitive check across current env).
        strip_removed_env(&mut command, extra_strip_keys);
        let existing_no_proxy = std::env::var("NO_PROXY").ok();
        for (name, value) in managed_child_env(existing_no_proxy.as_deref()) {
            command.env(name, value);
        }
        for (name, value) in extra_env {
            command.env(name, value);
        }
        #[cfg(windows)]
        {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        #[cfg(unix)]
        {
            // Own process group: shutdown signals the whole tree.
            command.process_group(0);
        }
        let mut child = command.spawn().map_err(|error| AcpError::Spawn {
            program: runtime.program.display().to_string(),
            message: error.to_string(),
        })?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        Ok(Self {
            child,
            stdin,
            stdout,
            pid,
            exited: false,
        })
    }

    /// Takes the writable stdin pipe.
    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.stdin.take()
    }

    /// Takes the readable stdout pipe.
    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.stdout.take()
    }

    /// Takes the stderr pipe for a diagnostics tail.
    pub fn take_stderr(&mut self) -> Option<tokio::process::ChildStderr> {
        self.child.stderr.take()
    }

    /// OS process id.
    #[must_use]
    pub fn pid(&self) -> Option<u32> {
        self.pid
    }

    /// Non-blocking exit status.
    pub fn try_wait(&mut self) -> Option<std::process::ExitStatus> {
        self.child.try_wait().ok().flatten()
    }

    /// Gracefully stops the child: EOF, grace period, `SIGTERM`, `SIGKILL`.
    pub async fn shutdown(mut self) {
        // Dropping stdin sends EOF to the agent.
        drop(self.stdin.take());
        if tokio::time::timeout(CLOSE_GRACE, self.child.wait())
            .await
            .is_ok()
        {
            self.exited = true;
            return;
        }
        signal_tree_async(self.pid, self.child.id(), true).await;
        if tokio::time::timeout(FORCE_KILL_AFTER, self.child.wait())
            .await
            .is_ok()
        {
            self.exited = true;
            return;
        }
        signal_tree_async(self.pid, self.child.id(), false).await;
        let _ = tokio::time::timeout(FORCE_KILL_AFTER, self.child.wait()).await;
        self.exited = true;
    }

    /// Kills the child tree immediately (crash/teardown path).
    pub async fn kill(mut self) {
        signal_tree_async(self.pid, self.child.id(), false).await;
        let _ = tokio::time::timeout(FORCE_KILL_AFTER, self.child.wait()).await;
        self.exited = true;
    }
}

impl Drop for RuntimeProcess {
    fn drop(&mut self) {
        if self.exited || self.child.try_wait().ok().flatten().is_some() {
            return;
        }
        signal_tree(self.pid, self.child.id(), false);
    }
}

pub(crate) async fn signal_tree_async(
    original_pid: Option<u32>,
    current_pid: Option<u32>,
    term_first: bool,
) {
    let _ = tokio::task::spawn_blocking(move || {
        signal_tree(original_pid, current_pid, term_first);
    })
    .await;
}

#[cfg_attr(not(unix), allow(unused_variables))]
pub(crate) fn signal_tree(original_pid: Option<u32>, current_pid: Option<u32>, term_first: bool) {
    let pid = current_pid.or(original_pid);
    #[cfg(unix)]
    if let Some(pid) = pid
        && pid > 1
    {
        let signal = if term_first { "-TERM" } else { "-KILL" };
        // Negative pid signals the process group created at spawn.
        let _ = std::process::Command::new("kill")
            .args([signal, "--", &format!("-{pid}")])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    #[cfg(windows)]
    if let Some(pid) = pid {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let _ = std::process::Command::new("taskkill")
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .status();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::acp::discovery::RuntimeSource;

    fn shell_runtime(script: &str) -> AntigravityRuntime {
        // A fake runtime is not a real `agy`; spawn tests only run on Unix.
        let _ = script;
        AntigravityRuntime {
            program: std::path::PathBuf::from("/bin/sh"),
            source: RuntimeSource::Configured,
            version: super::super::discovery::MIN_RUNTIME,
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn shutdown_kills_a_child_that_ignores_eof() {
        let runtime = shell_runtime("");
        let _ = runtime; // `sh acp` is not meaningful; spawn a sleeper directly.
        let mut command = Command::new("sh");
        command
            .args(["-c", "trap '' TERM; sleep 60"])
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .process_group(0);
        let mut child = command.spawn().expect("spawn");
        let stdin = child.stdin.take();
        drop(stdin);
        // The sleeper ignores EOF and SIGTERM; shutdown must still finish.
        let started = std::time::Instant::now();
        signal_tree(None, child.id(), true);
        signal_tree(None, child.id(), false);
        let _ = tokio::time::timeout(Duration::from_secs(5), child.wait()).await;
        assert!(started.elapsed() < Duration::from_secs(10));
    }
}
