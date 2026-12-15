//! Conveyor-aware `shell` tool routing build/test and background commands onto `JobService`.

use std::fmt::Write as _;
use std::time::Duration;

use async_trait::async_trait;
use oc_jobs::{Job, JobError, JobKind, JobState, LaneRequest, NewJob, classify};
use oc_tools::{ShellTool, Tool, ToolContext, ToolError, ToolResult, util};
use serde_json::{Value, json};

use super::output::{Tail, read_tail, status_exit, status_name, tail_body};
use super::{DEFAULT_TIMEOUT_MS, NO_TIMEOUT, clamp_priority, optional_i64};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TimeoutAction {
    KeepRunning,
    Stopped,
}

fn timeout_action(still_running: bool) -> TimeoutAction {
    if still_running {
        TimeoutAction::KeepRunning
    } else {
        TimeoutAction::Stopped
    }
}

/// Conveyor-aware replacement for [`oc_tools::ShellTool`].
#[derive(Debug, Clone)]
pub struct ShellJobTool {
    runtime: crate::Runtime,
    shell: ShellTool,
}

/// Compat alias.
pub type ShellLaneTool = ShellJobTool;

impl ShellJobTool {
    /// Builds the tool over a runtime that may have a [`oc_jobs::JobService`] attached.
    #[must_use]
    pub fn new(runtime: crate::Runtime) -> Self {
        Self {
            runtime,
            shell: ShellTool,
        }
    }
}

#[async_trait]
impl Tool for ShellJobTool {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &'static str {
        "Execute a shell command and return its output. Quote file paths containing spaces or special characters. Prefer dedicated tools over shell commands when possible. Build and test commands are serialized through the job conveyor (`job`) and wait for their turn unless `background: true` is passed (which returns a job id immediately and notifies your session automatically upon completion). Commands accept an optional timeout; 0 disables it."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "command": {
                    "type": "string",
                    "description": "Shell command string to execute"
                },
                "workdir": {
                    "type": "string",
                    "description": "Working directory. Defaults to workspace cwd."
                },
                "timeout": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Timeout in milliseconds (0 disables timeout; defaults to 300000 for conveyor-routed commands)."
                },
                "background": {
                    "type": "boolean",
                    "description": "Queue onto the job conveyor and return immediately; the job system automatically notifies your session when the job finishes."
                },
                "lane": {
                    "type": "string",
                    "description": "Explicit conveyor lane override (`cargo:...`, `node:...`, `default`, etc.)."
                },
                "priority": {
                    "type": "integer",
                    "description": "Queue priority inside the lane. Higher values run first; equal priorities stay FIFO."
                }
            },
            "required": ["command"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let command = util::required_string(&input, "command")?;
        let workdir_input = util::optional_string(&input, "workdir")?;
        let timeout_ms = util::optional_u64(&input, "timeout")?.unwrap_or(DEFAULT_TIMEOUT_MS);
        let explicit_lane =
            util::optional_string(&input, "lane")?.filter(|lane| !lane.trim().is_empty());
        let priority = optional_i64(&input, "priority")?.unwrap_or(0);
        let background = util::optional_bool(&input, "background")?.unwrap_or(false);

        let cwd = match workdir_input {
            Some(value) => util::resolve_from(&ctx.cwd, &value),
            None => ctx.cwd.clone(),
        };
        if let Err(reason) = oc_tools::shell_guard::check_shell_command(&command) {
            return Err(ToolError::new(reason));
        }

        let request = match explicit_lane {
            Some(lane) => Some(LaneRequest {
                lane,
                command: command.clone(),
            }),
            None => classify(&command, &cwd).or_else(|| {
                background.then(|| LaneRequest {
                    lane: "default".to_owned(),
                    command: command.clone(),
                })
            }),
        };
        let Some(request) = request else {
            return self.shell.execute(ctx, input).await;
        };
        let Some(jobs) = self.runtime.jobs() else {
            return self.shell.execute(ctx, input).await;
        };

        let tree_rev = if request.lane.starts_with("cargo:") {
            crate::job::tree_rev(&cwd.to_string_lossy()).await
        } else {
            None
        };
        let queued = jobs
            .enqueue_detailed(
                request.lane.clone(),
                NewJob {
                    kind: JobKind::Command,
                    command: request.command,
                    cwd,
                    priority: clamp_priority(priority),
                    owner_session: Some(ctx.session_id.clone()),
                    notify_session_id: Some(ctx.session_id.clone()),
                    notify_on_finish: background,
                    prompt: None,
                    reason: None,
                    label: None,
                    tree_rev,
                    depends_on: Vec::new(),
                    hold: false,
                    schedule: None,
                },
            )
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let job_id = queued.id;

        if background {
            let meta = json!({
                "lane": request.lane,
                "job": job_id,
                "ticket": job_id,
                "status": "queued",
                "notify": true,
                "subscribed": queued.subscribed,
            });
            return Ok(ToolResult::new(
                Some(format!(
                    "Queued job `{}` on lane `{}` (subscribed={}). Your session will be notified automatically upon completion.",
                    meta["job"].as_str().unwrap_or_default(),
                    request.lane,
                    queued.subscribed
                )),
                None,
                Some(meta),
            ));
        }

        self.await_job(
            &jobs,
            ctx,
            &job_id,
            &request.lane,
            timeout_ms,
            queued.subscribed,
        )
        .await
    }
}

impl ShellJobTool {
    async fn await_job(
        &self,
        jobs: &oc_jobs::JobService,
        ctx: &ToolContext,
        job_id: &str,
        lane: &str,
        timeout_ms: u64,
        subscribed: bool,
    ) -> Result<ToolResult, ToolError> {
        let timeout = if timeout_ms == 0 {
            NO_TIMEOUT
        } else {
            Duration::from_millis(timeout_ms).min(NO_TIMEOUT)
        };
        let job = match jobs.wait(job_id, timeout).await {
            Ok(job) => {
                jobs.suppress_notification(&job.id).await;
                job
            }
            Err(JobError::Timeout { .. }) => {
                let still_running = jobs
                    .unsubscribe(job_id, &ctx.session_id)
                    .await
                    .unwrap_or(false);
                let metadata = json!({
                    "lane": lane,
                    "job": job_id,
                    "ticket": job_id,
                    "status": "timeout",
                    "subscribed": subscribed,
                });
                let message = match timeout_action(still_running) {
                    TimeoutAction::KeepRunning => format!(
                        "Stopped waiting for job {job_id} after {timeout_ms} ms, but the run continues for its owner and other subscribers. Poll `job status` or call `job wait` to collect the result."
                    ),
                    TimeoutAction::Stopped => format!(
                        "Job {job_id} did not finish within {timeout_ms} ms and is no longer running. Retry with a larger timeout if the command is expected to take longer."
                    ),
                };
                return Err(ToolError::new(message).with_metadata(metadata));
            }
            Err(error) => return Err(ToolError::new(error.to_string())),
        };
        format_terminal_job(&job)
    }
}

fn format_terminal_job(job: &Job) -> Result<ToolResult, ToolError> {
    let status = status_name(&job.state);
    let mut metadata = json!({
        "lane": job.lane,
        "job": job.id,
        "ticket": job.id,
        "status": status,
        "truncated": false,
    });
    if let Some(exit) = status_exit(&job.state)
        && let Some(object) = metadata.as_object_mut()
    {
        object.insert("exit".to_owned(), json!(exit));
    }
    if let Some(path) = &job.output_path
        && let Some(object) = metadata.as_object_mut()
    {
        object.insert(
            "outputPath".to_owned(),
            Value::String(path.display().to_string()),
        );
    }
    let tail = match job.output_path.as_deref().map(read_tail) {
        Some(Ok(tail)) => tail,
        Some(Err(error)) => {
            return Err(ToolError::new(format!(
                "Unable to read output for job {}: {error}",
                job.id
            ))
            .with_metadata(metadata));
        }
        None => Tail {
            text: String::new(),
            truncated: false,
        },
    };
    if let Some(object) = metadata.as_object_mut() {
        object.insert("truncated".to_owned(), json!(tail.truncated));
    }
    let mut body = tail_body(tail);
    match &job.state {
        JobState::Cancelled => {
            return Err(
                ToolError::new(format!("Job {} was cancelled", job.id)).with_metadata(metadata)
            );
        }
        JobState::Failed { exit, message } => {
            let _ = write!(body, "\n\nExited with code {exit}: {message}");
        }
        _ => {}
    }
    Ok(ToolResult::new(Some(body), None, Some(metadata)))
}

#[cfg(test)]
mod tests {
    use super::{TimeoutAction, timeout_action};

    #[test]
    fn a_live_shared_run_keeps_running() {
        assert_eq!(timeout_action(true), TimeoutAction::KeepRunning);
    }

    #[test]
    fn the_last_interested_party_stops_the_run() {
        assert_eq!(timeout_action(false), TimeoutAction::Stopped);
    }
}
