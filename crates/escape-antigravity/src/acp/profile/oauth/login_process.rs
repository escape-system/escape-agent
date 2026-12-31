use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::task::JoinHandle;

use crate::acp::discovery::{AntigravityRuntime, REMOVED_ENVIRONMENT_KEYS};
use crate::acp::error::{AcpError, Result};
use crate::acp::process::{signal_tree, signal_tree_async};
use crate::acp::profile::{AntigravityAuthConfig, AntigravityProfile};
use crate::acp::session::AUTH_STDOUT_PREFIX;

use super::authorization::{LoginRedirectKind, PendingOAuthAuthorization, parse_authorization_url};
use super::callback::validate_login_code_response;

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Running `agy acp --login` headless/remote sign-in handle.
#[derive(Debug)]
pub struct CodeLoginProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    pid: Option<u32>,
    stdout_drain: Option<JoinHandle<()>>,
    stderr_drain: Option<JoinHandle<()>>,
    exited: bool,
    pub authorization: PendingOAuthAuthorization,
}

impl CodeLoginProcess {
    /// Launches `agy acp --gemini-dir <profile> --app-data-dir antigravity-acp --login`
    /// with `DISPLAY`/`WAYLAND_DISPLAY` cleared so `agy` prints the Google code URL on stdout.
    pub async fn start(
        runtime: &AntigravityRuntime,
        profile: &AntigravityProfile,
        auth: &AntigravityAuthConfig,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<Self> {
        Self::start_with_home(runtime, profile, auth, None, cwd, timeout).await
    }

    /// Same as [`Self::start`], preserving an explicit isolated `user_home` directory.
    pub async fn start_with_home(
        runtime: &AntigravityRuntime,
        profile: &AntigravityProfile,
        auth: &AntigravityAuthConfig,
        user_home: Option<&Path>,
        cwd: &Path,
        timeout: Duration,
    ) -> Result<Self> {
        profile.prepare(auth, user_home)?;
        let mut args = profile.acp_args_for_version(None, runtime.version);
        args.push("--login".to_owned());

        let mut command = Command::new(&runtime.program);
        command
            .args(&args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        for (k, _) in std::env::vars_os() {
            if let Some(upper) = k.to_str().map(str::to_ascii_uppercase)
                && (REMOVED_ENVIRONMENT_KEYS.contains(&upper.as_str())
                    || upper == "DISPLAY"
                    || upper == "WAYLAND_DISPLAY")
            {
                command.env_remove(&k);
            }
        }
        for (k, v) in profile.child_env(auth, true) {
            command.env(k, v);
        }
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(windows)]
        {
            command.creation_flags(CREATE_NO_WINDOW);
        }

        let mut child = command.spawn().map_err(|e| AcpError::Spawn {
            program: runtime.program.display().to_string(),
            message: e.to_string(),
        })?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| AcpError::Transport("--login stdout unavailable".to_owned()))?;
        let stderr_drain = child.stderr.take().map(|mut stderr| {
            tokio::spawn(async move {
                let _ = tokio::io::copy(&mut stderr, &mut tokio::io::sink()).await;
            })
        });
        let mut lines = BufReader::new(stdout).lines();
        let auth_url_res = await_login_url(&mut lines, timeout).await;

        let auth_url = match auth_url_res {
            Ok(url) => url,
            Err(err) => {
                drop(stdin);
                if let Some(h) = stderr_drain {
                    h.abort();
                }
                signal_tree_async(pid, child.id(), false).await;
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(err);
            }
        };

        // Keep stdout open and drained for the lifetime of the child so later writes never hit SIGPIPE.
        let stdout_drain = Some(tokio::spawn(async move {
            while let Ok(Some(_)) = lines.next_line().await {}
        }));

        let authorization = match parse_authorization_url(&auth_url, LoginRedirectKind::Code) {
            Ok(auth) => auth,
            Err(err) => {
                drop(stdin);
                if let Some(h) = stdout_drain {
                    h.abort();
                }
                if let Some(h) = stderr_drain {
                    h.abort();
                }
                signal_tree_async(pid, child.id(), false).await;
                let _ = child.kill().await;
                let _ = child.wait().await;
                return Err(err);
            }
        };
        Ok(Self {
            child,
            stdin,
            pid,
            stdout_drain,
            stderr_drain,
            exited: false,
            authorization,
        })
    }

    /// Writes the user-pasted code/callback URL to stdin and awaits login exit.
    pub async fn complete(mut self, response: &str, timeout: Duration) -> Result<()> {
        let validated =
            validate_login_code_response(&self.authorization, response).ok_or_else(|| {
                AcpError::InvalidParams(
                    "Paste the authorization code or callback URL from the Google page.".to_owned(),
                )
            })?;
        let Some(mut stdin) = self.stdin.take() else {
            return Err(AcpError::Transport(
                "--login stdin already closed".to_owned(),
            ));
        };
        stdin.write_all(format!("{validated}\n").as_bytes()).await?;
        stdin.flush().await?;
        drop(stdin);

        self.wait_for_exit(timeout).await
    }

    /// Waits for `agy --login` to finish flushing its token exchange after loopback callback delivery.
    pub async fn wait_loopback_complete(mut self, timeout: Duration) -> Result<()> {
        let _ = self.stdin.take();
        self.wait_for_exit(timeout).await
    }

    async fn wait_for_exit(&mut self, timeout: Duration) -> Result<()> {
        let res = match tokio::time::timeout(timeout, self.child.wait()).await {
            Ok(Ok(status)) => {
                self.exited = true;
                if status.success() {
                    Ok(())
                } else {
                    Err(AcpError::Exited(format!(
                        "Antigravity --login exited with status {status}"
                    )))
                }
            }
            Ok(Err(err)) => {
                self.exited = true;
                Err(AcpError::Io(err))
            }
            Err(_) => {
                signal_tree_async(self.pid, self.child.id(), false).await;
                let _ = self.child.kill().await;
                let _ = self.child.wait().await;
                self.exited = true;
                Err(AcpError::Timeout(timeout))
            }
        };
        self.abort_drains();
        res
    }

    /// Terminates an active headless `--login` child process cleanly on cancellation.
    pub async fn cancel(mut self) {
        self.stdin.take();
        signal_tree_async(self.pid, self.child.id(), false).await;
        let _ = self.child.kill().await;
        let _ = self.child.wait().await;
        self.exited = true;
        self.abort_drains();
    }

    fn abort_drains(&mut self) {
        if let Some(h) = self.stdout_drain.take() {
            h.abort();
        }
        if let Some(h) = self.stderr_drain.take() {
            h.abort();
        }
    }
}

impl Drop for CodeLoginProcess {
    fn drop(&mut self) {
        self.abort_drains();
        if !self.exited && self.child.try_wait().ok().flatten().is_none() {
            signal_tree(self.pid, self.child.id(), false);
        }
    }
}

async fn await_login_url(
    lines: &mut tokio::io::Lines<BufReader<tokio::process::ChildStdout>>,
    timeout: Duration,
) -> Result<String> {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            return Err(AcpError::Timeout(timeout));
        }
        match tokio::time::timeout(remaining, lines.next_line()).await {
            Ok(Ok(Some(line))) => {
                let trimmed = line.trim();
                if let Some(url) = trimmed.strip_prefix(AUTH_STDOUT_PREFIX) {
                    return Ok(url.trim().to_owned());
                }
                if trimmed.starts_with("https://accounts.google.com/") {
                    return Ok(trimmed.to_owned());
                }
            }
            Ok(Ok(None)) => {
                return Err(AcpError::Transport(
                    "Antigravity --login exited before printing a Google sign-in link.".to_owned(),
                ));
            }
            Ok(Err(err)) => return Err(AcpError::Io(err)),
            Err(_) => return Err(AcpError::Timeout(timeout)),
        }
    }
}
