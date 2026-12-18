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
}
