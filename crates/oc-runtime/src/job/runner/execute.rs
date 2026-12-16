use std::fs::{self, OpenOptions};
use std::io;
use std::path::PathBuf;
use std::process::Stdio;

use oc_jobs::{BoxFuture, Job, JobRunner, RunnerResult};
use oc_tools::sandbox::build_sandboxed_shell_command;
use oc_tools::util;

use crate::job::JOB_DIR;

use super::ProcessJobRunner;
use super::process::{exit_code, kill_tree};
use super::shell::select_shell;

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
