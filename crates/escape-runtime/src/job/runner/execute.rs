use std::fs::{self, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::process::Stdio;
use std::time::Duration;

use escape_jobs::{BoxFuture, Job, JobRunner, RunnerResult};
use escape_tools::sandbox::build_sandboxed_shell_command;
use escape_tools::util;

use crate::job::JOB_DIR;
use crate::job::process_tree::{kill_tree, no_window};

use super::ProcessJobRunner;
use super::process::exit_code;
use super::shell::select_shell;

/// Aborts the job-output progress monitor when the job finishes.
struct ProgressMonitor(Option<tokio::task::JoinHandle<()>>);

impl Drop for ProgressMonitor {
    fn drop(&mut self) {
        if let Some(task) = self.0.take() {
            task.abort();
        }
    }
}

/// Poll the captured job log and report real output growth as a heartbeat for
/// the owning session. The runtime throttles heartbeats to <= 1/s per source.
fn output_progress_monitor(
    store: &std::sync::Arc<escape_store::Store>,
    sessions: Vec<String>,
    path: PathBuf,
) -> ProgressMonitor {
    if sessions.is_empty() {
        return ProgressMonitor(None);
    }
    let store = std::sync::Arc::clone(store);
    let task = tokio::spawn(async move {
        let mut last_len = 0_u64;
        let mut ticker = tokio::time::interval(Duration::from_millis(200));
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let Ok(metadata) = tokio::fs::metadata(&path).await else {
                continue;
            };
            let len = metadata.len();
            if len > last_len {
                last_len = len;
                for session in &sessions {
                    crate::runtime::liveness::note_progress_for_store(&store, session, None, "job");
                }
            }
        }
    });
    ProgressMonitor(Some(task))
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
            let (sandbox_mode, writable_paths, scrub_secrets, session_env) = self
                .resolve_execution_policy(job.owner_session.as_deref())
                .await;
            let shell_args = kind.args(&shell);
            let (mut command, _sandboxed) = match build_sandboxed_shell_command(
                &shell,
                shell_args,
                &job.command,
                &job.cwd,
                sandbox_mode,
                &writable_paths,
                scrub_secrets,
            ) {
                Ok(pair) => pair,
                Err(error) => {
                    return RunnerResult {
                        exit: 127,
                        message: Some(error),
                        output_path: Some(output_path),
                    };
                }
            };
            command
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr));
            for (k, v) in session_env {
                command.env(k, v);
            }
            command
                .env("TERM", "xterm-256color")
                .env("ESCAPE_AGENT", "1")
                .env("AGENT", "1")
                .env(
                    "ESCAPE_SESSION_ID",
                    job.owner_session.clone().unwrap_or_default(),
                )
                .kill_on_drop(true);
            no_window(&mut command);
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
            let _progress_monitor = self.store_handle().map_or_else(
                || ProgressMonitor(None),
                |store| {
                    let mut sessions = Vec::new();
                    for candidate in job
                        .owner_session
                        .iter()
                        .chain(job.notify_session_id.iter())
                        .chain(job.subscribers.iter())
                    {
                        if !candidate.is_empty() && !sessions.contains(candidate) {
                            sessions.push(candidate.clone());
                        }
                    }
                    output_progress_monitor(&store, sessions, output_path.clone())
                },
            );

            let mut waited = None;
            let cancel_token = if let Some(jobs) = self.jobs_handle() {
                jobs.cancellation_token(&job.id)
                    .await
                    .or_else(|| self.token_table().get(&job.id))
            } else {
                self.token_table().get(&job.id)
            };
            if let Some(token) = cancel_token {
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
