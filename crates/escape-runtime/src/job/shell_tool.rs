//! Conveyor-aware `shell` tool routing build/test and background commands onto `JobService`.

use std::fmt::Write as _;
use std::time::Duration;

use async_trait::async_trait;
use escape_jobs::{Job, JobError, JobKind, JobState, LaneRequest, NewJob, classify};
use escape_tools::{ShellTool, Tool, ToolContext, ToolError, ToolResult, util};
use escape_types::{WaitKind, WaitStatus};
use serde_json::{Map, Value, json};

use crate::runtime::WaitHandle;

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

/// Conveyor-aware replacement for [`escape_tools::ShellTool`].
#[derive(Debug, Clone)]
pub struct ShellJobTool {
    runtime: crate::Runtime,
    shell: ShellTool,
}

/// Compat alias.
pub type ShellLaneTool = ShellJobTool;

impl ShellJobTool {
    /// Builds the tool over a runtime that may have a [`escape_jobs::JobService`] attached.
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

    #[allow(clippy::too_many_lines)]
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
        if let Err(reason) = escape_tools::shell_guard::check_shell_command(&command) {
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
            if command.contains("cargo ") || command.contains("scripts/build.sh") {
                tracing::debug!(
                    session_id = %ctx.session_id,
                    command_preview = %command.chars().take(120).collect::<String>(),
                    "shell command mentions cargo/build.sh but did not match a conveyor lane"
                );
            }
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
        let tool_call_id = crate::turn::current_tool_call_id().unwrap_or_default();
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
                    notify_on_finish: true,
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

        if !background {
            let wait = self
                .runtime
                .register_wait(
                    &ctx.session_id,
                    tool_call_id,
                    WaitKind::Shell,
                    &job_id,
                    true,
                    WaitStatus::Foreground,
                )
                .await
                .map_err(|error| ToolError::new(error.to_string()))?;
            let wait_id = wait.id().as_str().to_owned();
            let mut progress = Map::new();
            progress.insert("waitID".to_owned(), json!(wait_id));
            progress.insert("status".to_owned(), json!("running"));
            progress.insert("job".to_owned(), json!(job_id));
            progress.insert("ticket".to_owned(), json!(job_id));
            progress.insert("lane".to_owned(), json!(request.lane));
            progress.insert("subscribed".to_owned(), json!(true));
            crate::turn::report_tool_progress(progress);

            return self
                .await_job(
                    &jobs,
                    ctx,
                    &job_id,
                    &request.lane,
                    timeout_ms,
                    queued.subscribed,
                    wait,
                )
                .await;
        }

        let wait = self
            .runtime
            .register_wait(
                &ctx.session_id,
                tool_call_id,
                WaitKind::Shell,
                &job_id,
                false,
                WaitStatus::Detached,
            )
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let wait_id = wait.id().as_str().to_owned();
        spawn_job_wait_settler((*jobs).clone(), job_id.clone(), wait);
        let meta = json!({
            "lane": request.lane,
            "job": job_id,
            "ticket": job_id,
            "status": "queued",
            "notify": true,
            "subscribed": queued.subscribed,
            "waitID": wait_id,
        });
        Ok(ToolResult::new(
            Some(format!(
                "Queued job `{}` on lane `{}` (subscribed={}). Your session will be notified automatically upon completion.",
                meta["job"].as_str().unwrap_or_default(),
                request.lane,
                queued.subscribed
            )),
            None,
            Some(meta),
        ))
    }
}

impl ShellJobTool {
    #[allow(clippy::too_many_arguments)]
    async fn await_job(
        &self,
        jobs: &escape_jobs::JobService,
        ctx: &ToolContext,
        job_id: &str,
        lane: &str,
        timeout_ms: u64,
        subscribed: bool,
        wait: WaitHandle,
    ) -> Result<ToolResult, ToolError> {
        let timeout = if timeout_ms == 0 {
            NO_TIMEOUT
        } else {
            Duration::from_millis(timeout_ms).min(NO_TIMEOUT)
        };
        let wait_id = wait.id().as_str().to_owned();
        let detach = wait.detached();
        tokio::pin!(detach);
        let cancel_token = ctx.cancel.clone();
        let cancelled = async move {
            match cancel_token {
                Some(token) => token.cancelled().await,
                None => std::future::pending::<()>().await,
            }
        };
        tokio::pin!(cancelled);
        let job_future = jobs.wait(job_id, timeout);
        tokio::pin!(job_future);

        let job_result = tokio::select! {
            biased;
            () = &mut detach => {
                spawn_job_wait_settler(jobs.clone(), job_id.to_owned(), wait.clone());
                return Ok(detached_result(job_id, lane, &wait_id));
            }
            () = &mut cancelled => {
                if wait
                    .settle_if_foreground(WaitStatus::Cancelled, Some("cancelled"))
                    .is_some()
                {
                    let _ = jobs.unsubscribe(job_id, &ctx.session_id).await;
                    return Err(ToolError::new("Tool execution cancelled"));
                }
                if wait.is_detached() {
                    spawn_job_wait_settler(jobs.clone(), job_id.to_owned(), wait.clone());
                }
                return Err(ToolError::new("Tool execution cancelled"));
            }
            result = &mut job_future => result,
        };

        match job_result {
            Ok(job) => {
                let (status, reason) = job_wait_status(&job.state);
                match wait.lock_foreground_for_settle() {
                    Some(WaitStatus::Foreground) => {
                        jobs.suppress_notification_for(&job.id, &ctx.session_id)
                            .await;
                        wait.settle(status, reason.as_deref());
                        format_terminal_job(&job, subscribed)
                    }
                    Some(WaitStatus::Detached) => {
                        // Detach won before terminal settle: keep the
                        // completion notification and report the handoff.
                        Ok(detached_result(job_id, lane, &wait_id))
                    }
                    _ => {
                        wait.settle(status, reason.as_deref());
                        format_terminal_job(&job, subscribed)
                    }
                }
            }
            Err(JobError::Timeout { .. }) => {
                if wait
                    .settle_if_foreground(WaitStatus::Timeout, Some("timeout"))
                    .is_some()
                {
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
                // A detach that won makes the timeout inert: do not unsubscribe
                // and let the real job terminal state settle the wait.
                spawn_job_wait_settler(jobs.clone(), job_id.to_owned(), wait.clone());
                Ok(detached_result(job_id, lane, &wait_id))
            }
            Err(error) => {
                wait.settle(WaitStatus::Failed, Some(&error.to_string()));
                Err(ToolError::new(error.to_string()))
            }
        }
    }
}

fn detached_result(job_id: &str, lane: &str, wait_id: &str) -> ToolResult {
    let content = json!({
        "job": job_id,
        "ticket": job_id,
        "lane": lane,
        "status": "running",
        "background": true,
        "notify": true,
        "waitID": wait_id,
    });
    let metadata = json!({
        "waitID": wait_id,
        "job": job_id,
        "ticket": job_id,
        "lane": lane,
        "status": "running",
        "background": true,
        "notify": true,
        "subscribed": true,
    });
    ToolResult::new(Some(content.to_string()), Some(content), Some(metadata))
}

fn job_wait_status(state: &JobState) -> (WaitStatus, Option<String>) {
    match state {
        JobState::Succeeded { .. } => (WaitStatus::Completed, None),
        JobState::Failed { message, .. } => (WaitStatus::Failed, Some(message.clone())),
        JobState::Cancelled => (WaitStatus::Cancelled, Some("cancelled".to_owned())),
        _ => (WaitStatus::Failed, None),
    }
}

fn spawn_job_wait_settler(jobs: escape_jobs::JobService, job_id: String, wait: WaitHandle) {
    tokio::spawn(async move {
        match jobs.wait(&job_id, NO_TIMEOUT).await {
            Ok(job) => {
                let (status, reason) = job_wait_status(&job.state);
                wait.settle(status, reason.as_deref());
            }
            Err(JobError::UnknownJob(_)) => {
                tracing::warn!(
                    job_id = %job_id,
                    "job evicted before wait settled; settling wait neutrally as cancelled"
                );
                wait.settle(WaitStatus::Cancelled, Some("evicted"));
            }
            Err(error) => {
                wait.settle(WaitStatus::Failed, Some(&error.to_string()));
            }
        }
    });
}

fn format_terminal_job(job: &Job, subscribed: bool) -> Result<ToolResult, ToolError> {
    let status = status_name(&job.state);
    let mut metadata = json!({
        "lane": job.lane,
        "job": job.id,
        "ticket": job.id,
        "status": status,
        "subscribed": subscribed,
        "truncated": false,
    });
    if let Some(object) = metadata.as_object_mut()
        && let Some(started_ms) = job.started_ms
    {
        object.insert(
            "queueWaitMs".to_owned(),
            json!(started_ms.saturating_sub(job.queued_ms).max(0)),
        );
        if let Some(finished_ms) = job.finished_ms {
            object.insert(
                "runDurationMs".to_owned(),
                json!(finished_ms.saturating_sub(started_ms).max(0)),
            );
        }
    }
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
    use std::path::PathBuf;

    use escape_jobs::{Job, JobKind, JobState};

    use super::{TimeoutAction, format_terminal_job, timeout_action};

    #[test]
    fn a_live_shared_run_keeps_running() {
        assert_eq!(timeout_action(true), TimeoutAction::KeepRunning);
    }

    #[test]
    fn the_last_interested_party_stops_the_run() {
        assert_eq!(timeout_action(false), TimeoutAction::Stopped);
    }

    #[test]
    fn terminal_job_metadata_includes_queue_wait_run_duration_and_subscribed() {
        let job = Job {
            id: "job_42".to_owned(),
            kind: JobKind::Command,
            lane: "cargo:/repo".to_owned(),
            command: "cargo check".to_owned(),
            cwd: PathBuf::from("/repo"),
            priority: 0,
            owner_session: None,
            notify_session_id: None,
            notify_on_finish: false,
            prompt: None,
            reason: None,
            label: None,
            state: JobState::Succeeded { exit: 0 },
            depends_on: Vec::new(),
            parent_job_id: None,
            merged_into: None,
            merged_from: Vec::new(),
            schedule: None,
            run_count: 1,
            queued_ms: 1_000,
            started_ms: Some(15_500),
            finished_ms: Some(20_000),
            output_path: None,
            tree_rev: None,
            subscribers: Vec::new(),
            metadata: None,
        };
        let result = format_terminal_job(&job, true).expect("terminal result");
        let meta = result.metadata.expect("metadata");
        assert_eq!(meta["queueWaitMs"], 14_500);
        assert_eq!(meta["runDurationMs"], 4_500);
        assert_eq!(meta["subscribed"], true);
    }
}
