//! Supervisor & agent `job` conveyor tool (`queue`, `schedule`, `status`,
//! `list`, `wait`, `order`, `hold`, `release`, `merge`, `split`, `cancel`,
//! `restart`, `notify`).

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use oc_jobs::{
    Job, JobError, JobKind, JobScheduleSpec, JobService, MergeRequest, NewJob, RestartRequest,
    SplitRequest, classify,
};
use oc_store::{Delivery, NewInbox};
use oc_subagents::{Policy, Role};
use oc_tools::{Tool, ToolContext, ToolError, ToolResult, util};
use oc_types::MessageId;
use serde_json::{Value, json};

use crate::subagent::settings::settings_for_session;
use crate::subagent::tree::{load_info, load_node, load_tree, message_error, runtime_error};

use super::{DEFAULT_TIMEOUT_MS, NO_TIMEOUT, clamp_priority, optional_i64};

fn insert_schedule_props(props: &mut serde_json::Map<String, Value>) {
    props.insert("depends_on".to_owned(), json!({ "type": "array", "items": { "type": "string" }, "description": "Upstream job ids that must succeed before this job runs." }));
    props.insert("delay_ms".to_owned(), json!({ "type": "integer", "minimum": 0, "description": "One-shot delay in milliseconds before firing (`schedule` or `restart`)." }));
    props.insert("at_ms".to_owned(), json!({ "type": "integer", "description": "Absolute epoch ms trigger timestamp for `schedule`." }));
    props.insert("every_ms".to_owned(), json!({ "type": "integer", "minimum": 1, "description": "Repeating interval in milliseconds for `schedule`." }));
    props.insert("cron".to_owned(), json!({ "type": "string", "description": "Five-field cron expression (`min hour dom month dow`) for `schedule`." }));
    props.insert("tz".to_owned(), json!({ "type": "string", "description": "Timezone for cron (`UTC` or `+HH:MM` / `-HH:MM`)." }));
    props.insert("max_runs".to_owned(), json!({ "type": "integer", "minimum": 1, "description": "Maximum executions for repeating `schedule` jobs." }));
    props.insert("timeout_ms".to_owned(), json!({ "type": "integer", "minimum": 0, "description": "Wait budget in ms for `wait` (default 300000; 0 waits until terminal)." }));
    props.insert("include_terminal".to_owned(), json!({ "type": "boolean", "description": "Include recently completed/failed/merged/cancelled jobs in `status`/`list`." }));
    props.insert("session_id".to_owned(), json!({ "type": "string", "description": "Target session id for `notify` or `restart` resume." }));
    props.insert(
        "text".to_owned(),
        json!({ "type": "string", "description": "Notification message text for `notify`." }),
    );
    props.insert("tree_rev".to_owned(), json!({ "type": "string", "description": "Optional git tree revision key for cargo coalescing." }));
}

fn job_schema() -> Value {
    let mut schema = json!({
        "type": "object",
        "properties": {
            "action": {
                "type": "string",
                "enum": [
                    "queue", "schedule", "status", "list", "wait", "order",
                    "hold", "release", "merge", "split", "cancel", "restart", "notify"
                ],
                "description": "Conveyor operation to perform (`list` aliases `status`)."
            },
            "job_id": { "type": "string", "description": "Target job id for `status`, `wait`, `order`, `hold`, `release`, `split`, or `cancel`." },
            "ticket": { "type": "string", "description": "Compat alias for `job_id`." },
            "job_ids": { "type": "array", "items": { "type": "string" }, "description": "List of job ids to combine for `merge`." },
            "commands": { "type": "array", "items": { "type": "string" }, "description": "Replacement command steps for `split`." },
            "sequential": { "type": "boolean", "description": "For `split`: chain child jobs via `depends_on` sequentially when true." },
            "separator": { "type": "string", "description": "For `merge`: join separator when `command` is omitted (defaults to ` && `)." },
            "lane": { "type": "string", "description": "Lane name override (`cargo:...`, `node:...`, `default`, `prompt`, `restart`), or filter for `status`." },
            "command": { "type": "string", "description": "Shell command for `queue`/`schedule` or explicit compound command for `merge`." },
            "prompt": { "type": "string", "description": "Scheduled wakeup prompt text for `schedule` timer/cron jobs." },
            "resume_prompt": { "type": "string", "description": "Prompt delivered to the caller session after boot for `restart`." },
            "reason": { "type": "string", "description": "Human-readable reason for `restart`, `split`, or `queue`." },
            "label": { "type": "string", "description": "Short display label on the conveyor." },
            "cwd": { "type": "string", "description": "Working directory for command jobs (defaults to workspace cwd)." },
            "priority": { "type": "integer", "description": "Dispatch priority (higher runs first)." },
            "owner": { "type": "string", "description": "Owning session id (defaults to caller session)." },
            "notify": { "type": "boolean", "description": "Automatically notify the owning/requester session when the job finishes (defaults to true for `queue`/`schedule`)." },
            "hold": { "type": "boolean", "description": "Place a newly created `queue` or `merge` job in `held` state until `release`." }
        },
        "required": ["action"],
        "additionalProperties": false
    });
    if let Some(props) = schema.get_mut("properties").and_then(Value::as_object_mut) {
        insert_schedule_props(props);
    }
    schema
}

/// Supervisor and agent tool over [`oc_jobs::JobService`].
#[derive(Debug, Clone)]
pub struct JobTool {
    runtime: crate::Runtime,
}

/// Compat alias.
pub type LaneTool = JobTool;

impl JobTool {
    /// Builds the tool over a runtime.
    #[must_use]
    pub fn new(runtime: crate::Runtime) -> Self {
        Self { runtime }
    }

    fn jobs(&self) -> Result<Arc<JobService>, ToolError> {
        self.runtime
            .jobs()
            .ok_or_else(|| ToolError::new("The job conveyor service is not available."))
    }

    async fn ensure_session_in_tree(
        &self,
        caller_id: &str,
        target_id: &str,
    ) -> Result<(), ToolError> {
        if target_id == caller_id {
            return Ok(());
        }
        let exists = self
            .runtime
            .inner
            .config
            .store
            .get_session(target_id)
            .await
            .map_err(|error| ToolError::new(format!("StoreError: {error}")))?
            .is_some();
        if !exists {
            return Err(ToolError::new(format!(
                "SessionNotFoundError: session `{target_id}` does not exist"
            )));
        }
        let caller_root = self.runtime.session_root_id(caller_id).await;
        let target_root = self.runtime.session_root_id(target_id).await;
        if caller_root != target_root {
            return Err(ToolError::new(format!(
                "PermissionDeniedError: session `{target_id}` is outside this session tree"
            )));
        }
        Ok(())
    }

    async fn authorize_job_access(&self, caller_id: &str, job: &Job) -> Result<(), ToolError> {
        let Some(owner) = job.owner_session.as_deref() else {
            let caller = load_node(&self.runtime, caller_id).await?;
            if caller.depth == 0 || caller.role == Role::Coordinator {
                return Ok(());
            }
            return Err(ToolError::new(format!(
                "PermissionDeniedError: worker session `{caller_id}` may not access unowned job `{}`",
                job.id
            )));
        };
        self.ensure_session_in_tree(caller_id, owner).await
    }

    async fn load_authorized_job(
        &self,
        jobs: &JobService,
        caller_id: &str,
        job_id: &str,
    ) -> Result<Job, ToolError> {
        let job = jobs
            .job(job_id)
            .await
            .ok_or_else(|| ToolError::new(format!("unknown job `{job_id}`")))?;
        self.authorize_job_access(caller_id, &job).await?;
        Ok(job)
    }

    async fn authorize_depends_on(
        &self,
        jobs: &JobService,
        caller_id: &str,
        depends_on: &[String],
    ) -> Result<(), ToolError> {
        for dep_id in depends_on {
            self.load_authorized_job(jobs, caller_id, dep_id).await?;
        }
        Ok(())
    }
}

#[async_trait]
impl Tool for JobTool {
    fn name(&self) -> &'static str {
        "job"
    }

    fn description(&self) -> &'static str {
        "Supervise and schedule the durable `job` conveyor belt (`queue`, `schedule`, `status`/`list`, `wait`, `order`, `hold`, `release`, `merge`, `split`, `cancel`, `restart`, `notify`). Supports delayed/interval/cron timers, `depends_on` pipelines, merging duplicate jobs, splitting coarse jobs, automatic LLM completion notifications, and safe self-restart with post-boot wakeup."
    }

    fn schema(&self) -> Value {
        job_schema()
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let action = util::required_string(&input, "action")?;
        match action.as_str() {
            "queue" => self.queue(ctx, &input).await,
            "schedule" => self.schedule(ctx, &input).await,
            "order" => self.order(ctx, &input).await,
            "hold" => self.hold(ctx, &input).await,
            "release" => self.release(ctx, &input).await,
            "merge" => self.merge(ctx, &input).await,
            "split" => self.split(ctx, &input).await,
            "status" | "list" => self.status(ctx, &input).await,
            "wait" => self.wait(ctx, &input).await,
            "cancel" => self.cancel(ctx, &input).await,
            "restart" => self.restart(ctx, &input).await,
            "notify" => self.notify(ctx, &input).await,
            other => Err(ToolError::new(format!(
                "Invalid arguments: unknown job action `{other}`"
            ))),
        }
    }
}

impl JobTool {
    async fn queue(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let command = util::required_string(input, "command")?;
        if let Err(reason) = oc_tools::shell_guard::check_shell_command(&command) {
            return Err(ToolError::new(reason));
        }
        let cwd = resolve_cwd(ctx, input)?;
        let priority = clamp_priority(optional_i64(input, "priority")?.unwrap_or(0));
        let owner_override =
            util::optional_string(input, "owner")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = owner_override {
            self.ensure_session_in_tree(&ctx.session_id, target).await?;
        }
        let owner = owner_override.or_else(|| Some(ctx.session_id.clone()));
        let notify_target =
            util::optional_string(input, "session_id")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = notify_target {
            self.ensure_session_in_tree(&ctx.session_id, target).await?;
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
                    reason: util::optional_string(input, "reason")?,
                    label: util::optional_string(input, "label")?,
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

    async fn schedule(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let cwd = resolve_cwd(ctx, input)?;
        let command = util::optional_string(input, "command")?.filter(|c| !c.trim().is_empty());
        let prompt = util::optional_string(input, "prompt")?.filter(|p| !p.trim().is_empty());
        if let Some(cmd) = &command
            && let Err(reason) = oc_tools::shell_guard::check_shell_command(cmd)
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
            self.ensure_session_in_tree(&ctx.session_id, target).await?;
        }
        let owner = owner_override.or_else(|| Some(ctx.session_id.clone()));
        let notify_target =
            util::optional_string(input, "session_id")?.filter(|s| !s.trim().is_empty());
        if let Some(ref target) = notify_target {
            self.ensure_session_in_tree(&ctx.session_id, target).await?;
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
                    reason: util::optional_string(input, "reason")?,
                    label: util::optional_string(input, "label")?,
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

    async fn order(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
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

    async fn hold(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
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

    async fn release(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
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

    async fn merge(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_ids = string_array(input, "job_ids")?;
        for job_id in &job_ids {
            self.load_authorized_job(&jobs, &ctx.session_id, job_id)
                .await?;
        }
        let command = util::optional_string(input, "command")?;
        if let Some(cmd) = &command
            && let Err(reason) = oc_tools::shell_guard::check_shell_command(cmd)
        {
            return Err(ToolError::new(reason));
        }
        let separator = util::optional_string(input, "separator")?;
        if let Some(sep) = separator.as_deref() {
            if let Err(reason) = oc_tools::shell_guard::check_shell_command(sep) {
                return Err(ToolError::new(reason));
            }
            let sample = format!("echo ok {sep} echo ok");
            if let Err(reason) = oc_tools::shell_guard::check_shell_command(&sample) {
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
                label: util::optional_string(input, "label")?,
                hold: util::optional_bool(input, "hold")?.unwrap_or(false),
            })
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "job": merged })))
    }

    async fn split(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &job_id)
            .await?;
        let commands = string_array(input, "commands")?;
        for cmd in &commands {
            if let Err(reason) = oc_tools::shell_guard::check_shell_command(cmd) {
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
                reason: util::optional_string(input, "reason")?,
            })
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "parentId": job_id, "jobs": children })))
    }

    async fn status(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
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

    async fn wait(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let job_id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &job_id)
            .await?;
        let timeout = wait_timeout(input)?;
        let result = jobs.wait(&job_id, timeout).await;
        if result.is_ok() {
            jobs.suppress_notification(&job_id).await;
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

    async fn cancel(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let jobs = self.jobs()?;
        let id = target_job_id(input)?;
        self.load_authorized_job(&jobs, &ctx.session_id, &id)
            .await?;
        let cancelled = jobs
            .cancel(&id)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        Ok(ok_json(json!({ "jobId": id, "cancelled": cancelled })))
    }

    async fn restart(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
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
        }
        let session_id = target_session.or_else(|| Some(ctx.session_id.clone()));
        let reason = util::optional_string(input, "reason")?;
        let resume_prompt = util::optional_string(input, "resume_prompt")?
            .or_else(|| util::optional_string(input, "prompt").ok().flatten());
        let delay_ms = util::optional_u64(input, "delay_ms")?;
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

    async fn notify(&self, ctx: &ToolContext, input: &Value) -> Result<ToolResult, ToolError> {
        let session_id = util::required_string(input, "session_id")?;
        let text = util::required_string(input, "text")?;
        if text.trim().is_empty() {
            return Err(ToolError::new(
                "Invalid arguments: `text` must not be empty",
            ));
        }
        self.ensure_session_in_tree(&ctx.session_id, &session_id)
            .await?;
        let settings = settings_for_session(&self.runtime, &ctx.session_id).await;
        let from_node = load_node(&self.runtime, &ctx.session_id).await?;
        let to_node = load_node(&self.runtime, &session_id).await?;
        let to_info = load_info(&self.runtime, &session_id).await?;
        let tree = load_tree(&self.runtime, &[ctx.session_id.clone(), session_id.clone()]).await?;
        Policy::new(settings.limits)
            .can_message(&from_node, &to_node, &tree)
            .map_err(|error| message_error(&error))?;

        let message_id = MessageId::new().into_inner();
        let metadata = json!({
            "source": "peer",
            "from": ctx.session_id,
            "agent": from_node.agent,
            "kind": "note",
            "via": "job_notify",
        });
        self.runtime
            .enqueue_materialized(NewInbox {
                id: message_id.clone(),
                session_id: session_id.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": text,
                    "kind": "note",
                    "from": ctx.session_id,
                    "agent": from_node.agent,
                    "sender_session_id": ctx.session_id,
                    "sender_agent": from_node.agent,
                    "metadata": metadata,
                }),
                delivery: Delivery::Steer,
            })
            .await
            .map_err(|error| runtime_error(&error))?;
        self.runtime
            .notify(&session_id)
            .await
            .map_err(|error| runtime_error(&error))?;
        let _ = to_info;
        Ok(ok_json(
            json!({ "sessionID": session_id, "messageID": message_id }),
        ))
    }
}

fn ok_json(output: Value) -> ToolResult {
    ToolResult::new(
        Some(serde_json::to_string_pretty(&output).unwrap_or_else(|_| output.to_string())),
        None,
        Some(output),
    )
}

fn resolve_cwd(ctx: &ToolContext, input: &Value) -> Result<std::path::PathBuf, ToolError> {
    Ok(match util::optional_string(input, "cwd")? {
        Some(value) => util::resolve_from(&ctx.cwd, &value),
        None => ctx.cwd.clone(),
    })
}

fn optional_target_job_id(input: &Value) -> Result<Option<String>, ToolError> {
    if let Some(id) = util::optional_string(input, "job_id")?.filter(|v| !v.is_empty()) {
        return Ok(Some(id));
    }
    Ok(util::optional_string(input, "ticket")?.filter(|v| !v.is_empty()))
}

fn target_job_id(input: &Value) -> Result<String, ToolError> {
    optional_target_job_id(input)?
        .ok_or_else(|| ToolError::new("Invalid arguments: missing required argument `job_id`"))
}

fn string_array(input: &Value, key: &str) -> Result<Vec<String>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| {
                item.as_str().map(str::to_owned).ok_or_else(|| {
                    ToolError::new(format!(
                        "Invalid arguments: `{key}` entries must be strings"
                    ))
                })
            })
            .collect(),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be an array of strings"
        ))),
    }
}

fn parse_schedule_spec(input: &Value) -> Result<Option<JobScheduleSpec>, ToolError> {
    let delay_ms = util::optional_u64(input, "delay_ms")?;
    let at_ms = optional_i64(input, "at_ms")?;
    let every_ms = util::optional_u64(input, "every_ms")?;
    let cron = util::optional_string(input, "cron")?.filter(|s| !s.trim().is_empty());
    let tz = util::optional_string(input, "tz")?.filter(|s| !s.trim().is_empty());
    let max_runs =
        util::optional_u64(input, "max_runs")?.map(|n| u32::try_from(n).unwrap_or(u32::MAX));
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
    let Ok(tail) = super::output::read_tail(path) else {
        return;
    };
    if let Some(obj) = output.as_object_mut() {
        let truncated = tail.truncated;
        let body = super::output::tail_body(tail);
        let redacted = oc_tools::sandbox::redact_sensitive_output(&body).unwrap_or(body);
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
