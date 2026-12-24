//! `order`, `hold`, `release`, `merge`, `split`, `cancel` and `restart` actions
//! for the `job` tool.

use escape_jobs::{MergeRequest, RestartRequest, SplitRequest};
use escape_subagents::Role;
use escape_tools::{ToolContext, ToolError, ToolResult, util};
use serde_json::{Value, json};

use crate::job::{clamp_priority, optional_i64};
use crate::subagent::tree::load_node;

use super::JobTool;
use super::helpers::{ok_json, resolve_cwd, string_array, target_job_id};

impl JobTool {
    pub(super) async fn order(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &id)
            .await?;
        let priority = optional_i64(input, "priority")?.ok_or_else(|| {
            ToolError::new("Invalid arguments: missing required argument `priority`")
        })?;
        jobs.reorder(&id, clamp_priority(priority))
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "jobId": id, "priority": priority })))
    }

    pub(super) async fn hold(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &id)
            .await?;
        let job = jobs
            .hold(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "job": job })))
    }

    pub(super) async fn release(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &id)
            .await?;
        let job = jobs
            .release(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "job": job })))
    }

    pub(super) async fn merge(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_ids = string_array(input, "job_ids")?;
        for job_id in &job_ids {
            self.load_authorized_job(&jobs, &ctx.session_id, job_id)
                .await?;
        }
        let command = util::optional_string(input, "command")?.filter(|s| !s.trim().is_empty());
        if let Some(cmd) = &command
            && let Err(reason) = escape_tools::shell_guard::check_shell_command(cmd)
        {
            return Err(ToolError::new(reason));
        }
        let separator = util::optional_string(input, "separator")?.filter(|s| !s.trim().is_empty());
        if let Some(sep) = separator.as_deref() {
            if let Err(reason) = escape_tools::shell_guard::check_shell_command(sep) {
                return Err(ToolError::new(reason));
            }
            let sample = format!("echo ok {sep} echo ok");
            if let Err(reason) = escape_tools::shell_guard::check_shell_command(&sample) {
                return Err(ToolError::new(reason));
            }
        }
        let priority = optional_i64(input, "priority")?.map(clamp_priority);
        let merged = jobs
            .merge_jobs(MergeRequest {
                job_ids,
                command,
                separator,
                priority,
                owner_session: Some(ctx.session_id.clone()),
                label: util::optional_string(input, "label")?.filter(|s| !s.trim().is_empty()),
                hold: util::optional_bool(input, "hold")?.unwrap_or(false),
            })
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "job": merged })))
    }

    pub(super) async fn split(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &job_id)
            .await?;
        let commands = string_array(input, "commands")?;
        for cmd in &commands {
            if let Err(reason) = escape_tools::shell_guard::check_shell_command(cmd) {
                return Err(ToolError::new(reason));
            }
        }
        let priority = optional_i64(input, "priority")?.map(clamp_priority);
        let children = jobs
            .split_job(SplitRequest {
                job_id: job_id.clone(),
                commands,
                sequential: util::optional_bool(input, "sequential")?.unwrap_or(false),
                priority,
                reason: util::optional_string(input, "reason")?.filter(|s| !s.trim().is_empty()),
            })
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "parentId": job_id, "jobs": children })))
    }

    pub(super) async fn cancel(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &id)
            .await?;
        let cancelled = self
            .runtime
            .cancel_job_with_retry_cleanup(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "jobId": id, "cancelled": cancelled })))
    }

    pub(super) async fn restart(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let caller = load_node(&self.runtime, &ctx.session_id).await?;
        if caller.depth > 0 && caller.role != Role::Coordinator {
            return Err(ToolError::new(
                "PermissionDeniedError: worker subagents may not trigger a server restart",
            ));
        }
        let cwd = resolve_cwd(ctx, input)?;
        let target_session =
            util::optional_string(input, "session_id")?.filter(|s| !s.trim().is_empty());
        if let Some(ref sid) = target_session {
            self.ensure_session_in_tree(&ctx.session_id, sid).await?;
            self.ensure_coordinator_scope(
                &ctx.session_id,
                sid,
                ctx,
                "job",
                "PermissionDeniedError",
            )
            .await?;
        }
        let session_id = target_session.or_else(|| Some(ctx.session_id.clone()));
        let reason = util::optional_string(input, "reason")?.filter(|s| !s.trim().is_empty());
        let resume_prompt = util::optional_string(input, "resume_prompt")?
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                util::optional_string(input, "prompt")
                    .ok()
                    .flatten()
                    .filter(|s| !s.trim().is_empty())
            });
        let delay_ms = util::optional_u64(input, "delay_ms")?.filter(|n| *n > 0);
        let depends_on = string_array(input, "depends_on")?;
        self.authorize_depends_on(&jobs, &ctx.session_id, &depends_on)
            .await?;
        let job = jobs
            .request_restart(RestartRequest {
                session_id,
                reason,
                resume_prompt,
                cwd,
                delay_ms,
                depends_on,
            })
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({
            "id": job.id,
            "state": job.state.label(),
            "job": job,
        })))
    }
}
