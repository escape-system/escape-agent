//! `status`, `list` and `wait` inspection actions for the `job` tool.

use std::time::Duration;

use escape_jobs::{Job, JobError};
use escape_tools::{ToolContext, ToolError, ToolResult, util};
use serde_json::{Value, json};

use crate::job::output::{read_tail, tail_body};
use crate::job::{DEFAULT_TIMEOUT_MS, NO_TIMEOUT};

use super::JobTool;
use super::helpers::{ok_json, optional_target_job_id, target_job_id};

impl JobTool {
    pub(super) async fn status(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_id = optional_target_job_id(input)?;
        let lane = util::optional_string(input, "lane")?.filter(|v| !v.is_empty());
        let include_terminal = util::optional_bool(input, "include_terminal")?.unwrap_or(false);
        let output = if let Some(id) = job_id {
            let job = if let Some(found) = jobs.job(&id).await {
                self.authorize_job_access(&ctx.session_id, &found).await?;
                Some(found)
            } else {
                None
            };
            let mut value = json!({ "job": job });
            if let Some(job) = job.as_ref() {
                attach_job_output(&mut value, job);
            }
            value
        } else {
            let statuses = jobs.status(lane.as_deref()).await;
            let raw_list = jobs.jobs(lane.as_deref(), include_terminal).await;
            let mut list = Vec::with_capacity(raw_list.len());
            for job in raw_list {
                if self
                    .authorize_job_access(&ctx.session_id, &job)
                    .await
                    .is_ok()
                {
                    list.push(job);
                }
            }
            json!({ "lanes": statuses, "jobs": list })
        };
        Ok(ok_json(output))
    }

    pub(super) async fn wait(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &job_id)
            .await?;
        let timeout = wait_timeout(input)?;
        let tool_call_id = crate::turn::current_tool_call_id().unwrap_or_default();
        let wait = self
            .runtime
            .register_wait(
                &ctx.session_id,
                tool_call_id,
                escape_types::WaitKind::Shell,
                &job_id,
                false,
                escape_types::WaitStatus::Foreground,
            )
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let result = jobs.wait(&job_id, timeout).await;
        match &result {
            Ok(job) => {
                jobs.suppress_notification_for(&job_id, &ctx.session_id)
                    .await;
                let status = match &job.state {
                    escape_jobs::JobState::Succeeded { .. } => escape_types::WaitStatus::Completed,
                    escape_jobs::JobState::Cancelled => escape_types::WaitStatus::Cancelled,
                    _ => escape_types::WaitStatus::Failed,
                };
                wait.settle(status, None);
            }
            Err(JobError::Timeout { .. }) => {
                wait.settle(escape_types::WaitStatus::Timeout, Some("timeout"));
            }
            Err(error) => {
                wait.settle(escape_types::WaitStatus::Failed, Some(&error.to_string()));
            }
        }
        let current = if matches!(&result, Err(JobError::Timeout { .. })) {
            jobs.job(&job_id).await
        } else {
            None
        };
        let resolved_job = match &result {
            Ok(job) => Some(job.clone()),
            Err(_) => current.clone(),
        };
        let mut output = wait_result(result, current.as_ref())?;
        if let Some(job) = resolved_job.as_ref() {
            attach_job_output(&mut output, job);
        }
        Ok(ok_json(output))
    }
}

fn wait_timeout(input: &Value) -> Result<Duration, ToolError> {
    let timeout_ms = util::optional_u64(input, "timeout_ms")?.unwrap_or(DEFAULT_TIMEOUT_MS);
    Ok(if timeout_ms == 0 {
        NO_TIMEOUT
    } else {
        Duration::from_millis(timeout_ms).min(NO_TIMEOUT)
    })
}

fn attach_job_output(output: &mut Value, job: &Job) {
    let Some(path) = job.output_path.as_deref() else {
        return;
    };
    let Ok(tail) = read_tail(path) else {
        return;
    };
    if let Some(obj) = output.as_object_mut() {
        let truncated = tail.truncated;
        let body = tail_body(tail);
        let redacted = escape_tools::sandbox::redact_sensitive_output(&body).unwrap_or(body);
        obj.insert("outputTruncated".to_owned(), json!(truncated));
        obj.insert("outputTail".to_owned(), Value::String(redacted));
    }
}

fn wait_result(result: Result<Job, JobError>, current: Option<&Job>) -> Result<Value, ToolError> {
    match result {
        Ok(job) => Ok(json!({ "job": job })),
        Err(JobError::Timeout { .. }) => Ok(json!({ "job": current, "timedOut": true })),
        Err(error) => Err(ToolError::new(error.to_string())),
    }
}
