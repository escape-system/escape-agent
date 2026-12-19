//! Conveyor job integration: [`ProcessJobRunner`], job-aware [`ShellJobTool`]
//! (`shell`), and supervisor [`JobTool`] (`job`).

use std::hash::{Hash as _, Hasher as _};
use std::time::Duration;

use escape_tools::{ToolError, ToolRegistry};
use serde_json::Value;

pub mod deploy;
pub mod output;
mod process_tree;
mod runner;
mod shell_tool;
mod tool;

pub use deploy::{
    DeployExecutor, DeployPlan, DeployPlanError, DeployRequest, recover_deploy_runs,
    request_from_job, resolve_deploy_plan, session_for_job, validate_version,
};
pub use runner::{
    ProcessJobRunner, ProcessLaneRunner, cleanup_stale_job_logs, cleanup_stale_lane_logs,
};
pub use shell_tool::{ShellJobTool, ShellLaneTool};
pub use tool::{JobTool, LaneTool};

/// Default job wait (5 minutes) when caller omits `timeout_ms` / `timeout`.
pub const DEFAULT_TIMEOUT_MS: u64 = 5 * 60 * 1_000;
/// Maximum trailing lines returned inline by job tools.
pub const MAX_LINES: usize = 2_000;
/// Maximum trailing bytes returned inline by job tools.
pub const MAX_BYTES: usize = 50 * 1024;
const NO_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);
const JOB_DIR: &str = "escape-agent-jobs";
const TREE_REV_GIT_BUDGET: Duration = Duration::from_millis(500);

/// Best-effort git tree revision used to coalesce identical cargo runs.
pub(crate) async fn tree_rev(cwd: &str) -> Option<String> {
    let head = git_probe(cwd, &["rev-parse", "--short", "HEAD"]).await?;
    let status = git_probe(cwd, &["status", "--porcelain=v2", "--untracked-files=no"]).await?;
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    head.as_bytes().hash(&mut hasher);
    status.as_bytes().hash(&mut hasher);
    Some(format!("{head}+{:016x}", hasher.finish()))
}

async fn git_probe(cwd: &str, args: &[&str]) -> Option<String> {
    let mut command = tokio::process::Command::new("git");
    command.arg("-C").arg(cwd).args(args).kill_on_drop(true);
    process_tree::no_window(&mut command);
    let output = tokio::time::timeout(TREE_REV_GIT_BUDGET, command.output())
        .await
        .ok()?
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?;
    Some(text.trim().to_owned())
}

fn optional_i64(input: &Value, key: &str) -> Result<Option<i64>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_i64().map(Some).ok_or_else(|| {
            ToolError::new(format!("Invalid arguments: `{key}` must be an integer"))
        }),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be an integer"
        ))),
    }
}

fn clamp_priority(priority: i64) -> i32 {
    i32::try_from(priority).unwrap_or(if priority < 0 { i32::MIN } else { i32::MAX })
}

/// Runtime-owned `job` and job-aware `shell` tool factory.
#[derive(Debug, Clone)]
pub struct JobTools {
    runtime: crate::Runtime,
}

/// Compat alias.
pub type LaneTools = JobTools;

impl JobTools {
    /// Builds the job tools over the given runtime.
    #[must_use]
    pub fn new(runtime: crate::Runtime) -> Self {
        Self { runtime }
    }

    /// Registry containing `job` and the conveyor-aware `shell` tool.
    #[must_use]
    pub fn registry(&self) -> ToolRegistry {
        let mut registry = ToolRegistry::new();
        registry.register(std::sync::Arc::new(JobTool::new(self.runtime.clone())));
        registry.register(std::sync::Arc::new(ShellJobTool::new(self.runtime.clone())));
        registry
    }
}
