//! Supervisor & agent `job` conveyor tool (`queue`, `schedule`, `status`,
//! `list`, `wait`, `order`, `hold`, `release`, `merge`, `split`, `cancel`,
//! `restart`, `notify`, `deploy`).

use std::sync::Arc;

use async_trait::async_trait;
use escape_jobs::JobService;
use escape_tools::{Tool, ToolContext, ToolError, ToolResult, util};
use serde_json::Value;

mod auth;
mod control;
mod deploy;
mod helpers;
mod notify;
mod query;
mod queue;
mod schema;

/// Supervisor and agent tool over [`escape_jobs::JobService`].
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
}

#[async_trait]
impl Tool for JobTool {
    fn name(&self) -> &'static str {
        "job"
    }

    fn description(&self) -> &'static str {
        "Supervise and schedule the durable `job` conveyor belt (`queue`, `schedule`, `status`/`list`, `wait`, `order`, `hold`, `release`, `merge`, `split`, `cancel`, `restart`, `notify`, `deploy`). Supports delayed/interval/cron timers, `depends_on` pipelines, merging duplicate jobs, splitting coarse jobs, automatic LLM completion notifications, safe self-restart with post-boot wakeup, and staged safe deploy with health gate and rollback."
    }

    fn schema(&self) -> Value {
        schema::job_schema()
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let action = util::required_string(&input, "action")?;
        let normalized = action.trim().to_ascii_lowercase();
        match normalized.as_str() {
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
            "deploy" => self.deploy(ctx, &input).await,
            other => Err(ToolError::new(format!(
                "Invalid arguments: unknown job action `{other}`"
            ))),
        }
    }
}
