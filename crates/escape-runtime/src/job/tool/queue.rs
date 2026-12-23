//! `queue` and `schedule` actions for the `job` tool.

use escape_jobs::{JobKind, JobScheduleSpec, NewJob, classify};
use escape_tools::{ToolContext, ToolError, ToolResult, util};
use serde_json::{Value, json};

use crate::job::{clamp_priority, optional_i64};

use super::JobTool;
use super::helpers::{ok_json, resolve_cwd, string_array};

impl JobTool {
    async fn authorize_target_session(
        &self,
        ctx: &ToolContext,
        target: &str,
    ) -> Result<(), ToolError> {
        self.ensure_session_in_tree(&ctx.session_id, target).await?;
        let from_node = crate::subagent::tree::load_node(&self.runtime, &ctx.session_id).await?;
        let to_node = crate::subagent::tree::load_node(&self.runtime, target).await?;
        let directory = ctx.directory.to_string_lossy().into_owned();
        crate::subagent::rules::check_foreman_direct(
            &self.runtime,
            &ctx.session_id,
            &directory,
            "job",
            "SiblingScopeError",
            &from_node,
            &to_node,
        )
        .await
    }

    pub(super) async fn queue(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let command = util::required_string(input, "command")?;
        if let Err(reason) = escape_tools::shell_guard::check_shell_command(&command) {
            return Err(ToolError::new(reason));
        }
        let cwd = resolve_cwd(ctx, input)?;
        let priority = clamp_priority(optional_i64(input, "priority")?.unwrap_or(0));
        let owner_override =
            util::optional_string(input, "owner")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = owner_override {
            self.authorize_target_session(ctx, target).await?;
        }
        let owner = owner_override.or_else(|| Some(ctx.session_id.clone()));
        let notify_target =
            util::optional_string(input, "session_id")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = notify_target {
            self.authorize_target_session(ctx, target).await?;
        }
        let notify_session_id = notify_target.or_else(|| owner.clone());
        let notify_on_finish = util::optional_bool(input, "notify")?.unwrap_or(true);
        let hold = util::optional_bool(input, "hold")?.unwrap_or(false);
        let depends_on = string_array(input, "depends_on")?;
        self.authorize_depends_on(&jobs, &ctx.session_id, &depends_on)
            .await?;
        let lane =
            match util::optional_string(input, "lane")?.filter(|lane| !lane.trim().is_empty()) {
                Some(lane) => lane,
                None => classify(&command, &cwd).map_or_else(|| "default".to_owned(), |r| r.lane),
            };
        let tree_rev = if !hold && depends_on.is_empty() {
            match util::optional_string(input, "tree_rev")?.filter(|rev| !rev.trim().is_empty()) {
                Some(rev) => Some(rev),
                None if lane.starts_with("cargo:") => {
                    crate::job::tree_rev(&cwd.to_string_lossy()).await
                }
                None => None,
            }
        } else {
            None
        };
        let schedule = parse_schedule_spec(input)?;
        let res = jobs
            .enqueue_detailed(
                lane.clone(),
                NewJob {
                    kind: JobKind::Command,
                    command,
                    cwd,
                    priority,
                    owner_session: owner,
                    notify_session_id,
                    notify_on_finish,
                    prompt: None,
                    reason: util::optional_string(input, "reason")?
                        .filter(|s| !s.trim().is_empty()),
                    label: util::optional_string(input, "label")?.filter(|s| !s.trim().is_empty()),
                    tree_rev,
                    depends_on,
                    hold,
                    schedule,
                },
            )
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let state = jobs
            .job(&res.id)
            .await
            .map_or("queued", |j| j.state.label());
        Ok(ok_json(json!({
            "id": res.id,
            "lane": lane,
            "state": state,
            "subscribed": res.subscribed,
            "notifyOnFinish": notify_on_finish,
        })))
    }

    pub(super) async fn schedule(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let cwd = resolve_cwd(ctx, input)?;
        let command = util::optional_string(input, "command")?.filter(|c| !c.trim().is_empty());
        let prompt = util::optional_string(input, "prompt")?.filter(|p| !p.trim().is_empty());
        if let Some(cmd) = &command
            && let Err(reason) = escape_tools::shell_guard::check_shell_command(cmd)
        {
            return Err(ToolError::new(reason));
        }
        if command.is_none() && prompt.is_none() {
            return Err(ToolError::new(
                "Invalid arguments: `schedule` requires either `prompt` or `command`",
            ));
        }
        let kind = if command.is_some() {
            JobKind::Command
        } else {
            JobKind::Prompt
        };
        let lane = match util::optional_string(input, "lane")?.filter(|l| !l.trim().is_empty()) {
            Some(l) => l,
            None => command.as_deref().map_or_else(
                || "prompt".to_owned(),
                |c| classify(c, &cwd).map_or_else(|| "default".to_owned(), |r| r.lane),
            ),
        };
        let owner_override =
            util::optional_string(input, "owner")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = owner_override {
            self.authorize_target_session(ctx, target).await?;
        }
        let owner = owner_override.or_else(|| Some(ctx.session_id.clone()));
        let notify_target =
            util::optional_string(input, "session_id")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = notify_target {
            self.authorize_target_session(ctx, target).await?;
        }
        let notify_session_id = notify_target.or_else(|| owner.clone());
        let schedule = parse_schedule_spec(input)?;
        let depends_on = string_array(input, "depends_on")?;
        self.authorize_depends_on(&jobs, &ctx.session_id, &depends_on)
            .await?;
        if schedule.is_none() && depends_on.is_empty() {
            return Err(ToolError::new(
                "Invalid arguments: `schedule` requires a timer (`delay_ms`/`at_ms`/`every_ms`/`cron`) or `depends_on`",
            ));
        }
        let id = jobs
            .enqueue(
                lane.clone(),
                NewJob {
                    kind,
                    command: command.unwrap_or_default(),
                    cwd,
                    priority: clamp_priority(optional_i64(input, "priority")?.unwrap_or(0)),
                    owner_session: owner,
                    notify_session_id: notify_session_id.clone(),
                    notify_on_finish: util::optional_bool(input, "notify")?.unwrap_or(true),
                    prompt,
                    reason: util::optional_string(input, "reason")?
                        .filter(|s| !s.trim().is_empty()),
                    label: util::optional_string(input, "label")?.filter(|s| !s.trim().is_empty()),
                    tree_rev: None,
                    depends_on,
                    hold: util::optional_bool(input, "hold")?.unwrap_or(false),
                    schedule,
                },
            )
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let job = jobs.job(&id).await;
        Ok(ok_json(json!({ "id": id, "job": job })))
    }
}

fn parse_schedule_spec(input: &Value) -> Result<Option<JobScheduleSpec>, ToolError> {
    let delay_ms = util::optional_u64(input, "delay_ms")?.filter(|n| *n > 0);
    let at_ms = optional_i64(input, "at_ms")?.filter(|n| *n > 0);
    let every_ms = util::optional_u64(input, "every_ms")?.filter(|n| *n > 0);
    let cron = util::optional_string(input, "cron")?.filter(|s| !s.trim().is_empty());
    let tz = util::optional_string(input, "tz")?.filter(|s| !s.trim().is_empty());
    let max_runs = util::optional_u64(input, "max_runs")?
        .filter(|n| *n > 0)
        .map(|n| u32::try_from(n).unwrap_or(u32::MAX));
    if delay_ms.is_none() && at_ms.is_none() && every_ms.is_none() && cron.is_none() {
        return Ok(None);
    }
    Ok(Some(JobScheduleSpec {
        delay_ms,
        at_ms,
        every_ms,
        cron,
        tz,
        ends_at_ms: None,
        max_runs,
    }))
}
