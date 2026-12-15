//! Process runner executing command jobs under `<temp>/opencode-jobs`.

#[cfg(windows)]
use std::ffi::OsString;
use std::fs::{self, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use oc_jobs::{BoxFuture, CancellationTokens, Job, JobRunner, JobService, RunnerResult};
use oc_tools::util;
use tokio::process::Command;

use super::JOB_DIR;

type TokenSlot = std::sync::Arc<std::sync::Mutex<Option<CancellationTokens>>>;

/// [`JobRunner`] that executes command jobs in `job.cwd` with captured output logs.
#[derive(Debug, Clone, Default)]
pub struct ProcessJobRunner {
    tokens: TokenSlot,
}

/// Compat alias.
pub type ProcessLaneRunner = ProcessJobRunner;

impl ProcessJobRunner {
    /// Builds a runner with a cancellation table.
    #[must_use]
    pub fn new(tokens: CancellationTokens) -> Self {
        Self {
            tokens: std::sync::Arc::new(std::sync::Mutex::new(Some(tokens))),
        }
    }

    /// Builds an unbound runner; attach via [`Self::bind`].
    #[must_use]
    pub fn unbound() -> Self {
        Self::default()
    }

    /// Builds a runner bound to an existing `JobService`.
    #[must_use]
    pub fn for_service(service: &JobService) -> Self {
        Self::new(service.tokens())
    }

    /// Attaches the cancellation table of `service`.
    pub fn bind(&self, service: &JobService) {
        *self
            .tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(service.tokens());
    }

    fn token_table(&self) -> CancellationTokens {
        self.tokens
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
            .unwrap_or_default()
    }
}

impl JobRunner for ProcessJobRunner {
    #[allow(clippy::too_many_lines)] // Spawn, capture and cancellation stay unified.
    fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async move {
            let output_path = match output_path(&job.id) {
                Ok(path) => path,
                Err(error) => {
                    return RunnerResult {
                        exit: 127,
                        message: Some(format!("Unable to create job output file: {error}")),
                        output_path: None,
                    };
                }
            };
            let file = match OpenOptions::new()
                .create(true)
                .write(true)
                .truncate(true)
                .open(&output_path)
            {
                Ok(file) => file,
                Err(error) => {
                    return RunnerResult {
                        exit: 127,
                        message: Some(format!("Unable to create job output file: {error}")),
                        output_path: Some(output_path),
                    };
                }
            };
            let Ok(stdout) = file.try_clone() else {
                return RunnerResult {
                    exit: 127,
                    message: Some("Unable to duplicate stdout handle".to_owned()),
                    output_path: Some(output_path),
                };
            };
            let Ok(stderr) = stdout.try_clone() else {
                return RunnerResult {
                    exit: 127,
                    message: Some("Unable to duplicate stderr handle".to_owned()),
                    output_path: Some(output_path),
                };
            };
            drop(file);

            let (shell, kind) = select_shell();
            let mut command = Command::new(&shell);
            kind.apply(&mut command, &shell, &job.command);
            command
                .current_dir(&job.cwd)
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr))
                .env("TERM", "xterm-256color")
                .env("OPENCODE", "1")
                .env("AGENT", "1")
                .env(
                    "OPENCODE_SESSION_ID",
                    job.owner_session.clone().unwrap_or_default(),
                )
                .kill_on_drop(true);
            #[cfg(unix)]
            command.process_group(0);

            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(error) => {
                    return RunnerResult {
                        exit: 127,
                        message: Some(format!(
                            "Unable to execute command `{}`: {error}",
                            job.command
                        )),
                        output_path: Some(output_path),
                    };
                }
            };
            let pid = child.id().unwrap_or(0);

            let mut waited = None;
            if let Some(token) = self.token_table().get(&job.id) {
                tokio::select! {
                    biased;
                    () = token.cancelled() => {
                        kill_tree(pid).await;
                    }
                    result = child.wait() => waited = Some(result),
                }
            } else {
                waited = Some(child.wait().await);
            }

            let status = match waited {
                Some(Ok(status)) => status,
                Some(Err(error)) => {
                    return RunnerResult {
                        exit: 127,
                        message: Some(format!("Unable to wait for command: {error}")),
                        output_path: Some(output_path),
                    };
                }
                None => {
                    let _ = child.kill().await;
                    let _ = child.wait().await;
                    return RunnerResult {
                        exit: 130,
                        message: Some("job was cancelled".to_owned()),
                        output_path: Some(output_path),
                    };
                }
            };

            RunnerResult {
                exit: exit_code(status),
                message: None,
                output_path: Some(output_path),
            }
        })
    }
}

/// Prunes stale job capture files older than `max_age` under `<temp>/opencode-jobs`.
pub fn cleanup_stale_job_logs(max_age: Duration) -> usize {
    cleanup_dir_logs(&std::env::temp_dir().join(JOB_DIR), max_age)
        + cleanup_dir_logs(&std::env::temp_dir().join("opencode-lanes"), max_age)
}

/// Compat alias.
pub fn cleanup_stale_lane_logs(max_age: Duration) -> usize {
    cleanup_stale_job_logs(max_age)
}

fn cleanup_dir_logs(directory: &Path, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    let cutoff = std::time::SystemTime::now().checked_sub(max_age);
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("log") {
            continue;
        }
        let stale = match (entry.metadata().and_then(|m| m.modified()), cutoff) {
            (Ok(modified), Some(limit)) => modified < limit,
            _ => false,
        };
        if stale && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}

fn output_path(job_id: &str) -> io::Result<PathBuf> {
    let directory = std::env::temp_dir().join(JOB_DIR);
    fs::create_dir_all(&directory)?;
    let safe: String = job_id
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect();
    Ok(directory.join(format!("job-{safe}-{:016x}.log", util::unique())))
}

fn exit_code(status: std::process::ExitStatus) -> i32 {
    if let Some(code) = status.code() {
        return code;
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return 128 + signal;
        }
    }
    -1
}

async fn kill_tree(pid: u32) {
    if pid <= 1 {
        return;
    }
    #[cfg(windows)]
    {
        let _ = Command::new("taskkill")
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .await;
    }
    #[cfg(unix)]
    {
        for signal in ["-TERM", "-KILL"] {
            let _ = Command::new("kill")
                .arg(signal)
                .arg(format!("-{pid}"))
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
                .await;
            if signal == "-TERM" {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = pid;
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ShellKind {
    Posix,
    #[cfg(windows)]
    PowerShell,
    #[cfg(windows)]
    Cmd,
}

impl ShellKind {
    fn apply(self, command: &mut Command, shell: &Path, source: &str) {
        match self {
            #[cfg(windows)]
            Self::Cmd => {
                command.arg("/c").arg(source);
            }
            #[cfg(windows)]
            Self::PowerShell => {
                command
                    .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-Command"])
                    .arg(source);
            }
            Self::Posix => {
                if util::shell_supports_pipefail(shell) {
                    command.args(["-o", "pipefail", "-c"]).arg(source);
                } else {
                    command.arg("-c").arg(source);
                }
            }
        }
    }
}

fn select_shell() -> (PathBuf, ShellKind) {
    #[cfg(windows)]
    {
        if let Some(path) = find_in_path("pwsh") {
            return (path, ShellKind::PowerShell);
        }
        if let Some(path) = find_in_path("powershell") {
            return (path, ShellKind::PowerShell);
        }
        if let Some(git) = find_in_path("git")
            && let Some(parent) = git.parent().and_then(Path::parent)
        {
            let bash = parent.join("bin").join("bash.exe");
            if bash.is_file() {
                return (bash, ShellKind::Posix);
            }
        }
        if let Some(comspec) = std::env::var_os("COMSPEC") {
            return (PathBuf::from(comspec), ShellKind::Cmd);
        }
        (PathBuf::from("cmd.exe"), ShellKind::Cmd)
    }
    #[cfg(unix)]
    {
        if let Some(shell) = std::env::var_os("SHELL") {
            let path = PathBuf::from(shell);
            if allowed_shell(&path) && path.is_file() {
                return (path, ShellKind::Posix);
            }
        }
        for candidate in ["/bin/bash", "/usr/bin/bash", "/bin/zsh", "/bin/sh"] {
            let path = PathBuf::from(candidate);
            if path.is_file() {
                return (path, ShellKind::Posix);
            }
        }
        (PathBuf::from("/bin/sh"), ShellKind::Posix)
    }
}

#[cfg(unix)]
fn allowed_shell(path: &Path) -> bool {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(name.as_str(), "bash" | "sh" | "zsh" | "ksh")
}

#[cfg(windows)]
fn find_in_path(name: &str) -> Option<PathBuf> {
    let path: OsString = std::env::var_os("PATH")?;
    for directory in std::env::split_paths(&path) {
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Some(candidate);
        }
        if Path::new(name).extension().is_none() {
            for extension in ["exe", "cmd", "bat", "com"] {
                let candidate = directory.join(format!("{name}.{extension}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use oc_jobs::{JobKind, JobRunner, JobState};

    fn test_job(command: &str) -> Job {
        Job {
            id: format!("job_{:016x}", util::unique()),
            kind: JobKind::Command,
            lane: "cargo:test".to_owned(),
            command: command.to_owned(),
            cwd: std::env::temp_dir(),
            priority: 0,
            owner_session: None,
            notify_session_id: None,
            notify_on_finish: false,
            prompt: None,
            reason: None,
            label: None,
            state: JobState::Queued,
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 0,
            queued_ms: 0,
            started_ms: None,
            finished_ms: None,
            output_path: None,
            tree_rev: None,
            subscribers: Vec::new(),
            metadata: None,
        }
    }

    #[tokio::test]
    async fn failing_pipeline_fails_the_job() {
        let runner = ProcessJobRunner::unbound();
        let result = runner.run(&test_job("exit 3 | cat")).await;
        assert_eq!(result.exit, 3, "{result:?}");
    }

    #[tokio::test]
    async fn succeeding_pipeline_succeeds_the_job() {
        let runner = ProcessJobRunner::unbound();
        let result = runner.run(&test_job("true | true")).await;
        assert_eq!(result.exit, 0, "{result:?}");
    }
}
