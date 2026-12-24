//! Session-tree and job ownership authorization for the `job` tool.

use escape_jobs::{Job, JobService};
use escape_subagents::Role;
use escape_tools::ToolError;

use crate::subagent::tree::load_node;

use super::JobTool;

impl JobTool {
    pub(super) async fn ensure_session_in_tree(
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

    pub(super) async fn authorize_job_access(
        &self,
        caller_id: &str,
        job: &Job,
    ) -> Result<(), ToolError> {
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

    pub(super) async fn load_authorized_job(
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

    pub(super) async fn authorize_depends_on(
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

    /// Enforces `check_foreman_direct` and coordinator-scope isolation when a
    /// coordinator targets a sibling worker/coordinator (used by `restart` and
    /// `deploy`).
    pub(super) async fn ensure_coordinator_scope(
        &self,
        caller_id: &str,
        target_id: &str,
        ctx: &escape_tools::ToolContext,
        tool: &str,
        prefix: &str,
    ) -> Result<(), ToolError> {
        if target_id == caller_id {
            return Ok(());
        }
        let from_node = load_node(&self.runtime, caller_id).await?;
        let to_node = load_node(&self.runtime, target_id).await?;
        let directory = ctx.directory.to_string_lossy().into_owned();
        crate::subagent::rules::check_foreman_direct(
            &self.runtime,
            caller_id,
            &directory,
            tool,
            prefix,
            &from_node,
            &to_node,
        )
        .await?;
        if from_node.role == Role::Coordinator
            && from_node.id != to_node.id
            && to_node.coordinator_id.as_deref() != Some(from_node.id.as_str())
            && to_node.parent_id.as_deref() != Some(from_node.id.as_str())
            && to_node.peer_id.as_deref() != Some(from_node.id.as_str())
        {
            let tree = crate::subagent::tree::load_tree(
                &self.runtime,
                &[caller_id.to_owned(), target_id.to_owned()],
            )
            .await?;
            if let Err(error) =
                escape_subagents::Policy::default().can_write(&from_node, &to_node, &tree)
            {
                return Err(ToolError::new(format!("{prefix}: {error}")));
            }
        }
        Ok(())
    }
}
