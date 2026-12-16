//! Supervisor & agent `job` conveyor tool (`queue`, `schedule`, `status`,
//! `list`, `wait`, `order`, `hold`, `release`, `merge`, `split`, `cancel`,
//! `restart`, `notify`).

use std::sync::Arc;

use async_trait::async_trait;
use oc_jobs::JobService;
use oc_tools::{Tool, ToolContext, ToolError, ToolResult, util};
use serde_json::Value;

mod auth;
mod control;
mod helpers;
mod notify;
mod query;
mod queue;
mod schema;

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
        schema::job_schema()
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
