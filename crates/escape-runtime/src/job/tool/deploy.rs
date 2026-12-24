//! `deploy` action for the `job` tool: safe deploy of a workspace service.

use std::sync::Arc;

use escape_jobs::{JobKind, budgets_configured};
use escape_tools::{ToolContext, ToolError, ToolResult, util};
use serde_json::{Value, json};

use crate::job::deploy::{
    DeployRequest, ensure_deploy_executor, resolve_deploy_plan, validate_version,
};

use super::JobTool;
use super::helpers::ok_json;

impl JobTool {
    pub(super) async fn deploy(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let service_id = optional_any(input, "serviceID", "service_id")?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .ok_or_else(|| {
                ToolError::new("Invalid arguments: missing required argument `serviceID`")
            })?;
        let session_id = optional_any(input, "sessionID", "session_id")?
            .map(|value| value.trim().to_owned())
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| ctx.session_id.clone());
        self.ensure_session_in_tree(&ctx.session_id, &session_id)
            .await?;
        self.ensure_coordinator_scope(
            &ctx.session_id,
            &session_id,
            ctx,
            "job",
            "PermissionDeniedError",
        )
        .await?;
        let request = DeployRequest {
            service_id,
            repo_id: optional_any(input, "repoID", "repo_id")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            recipe_id: optional_any(input, "recipeID", "recipe_id")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            artifact_path: optional_any(input, "artifactPath", "artifact_path")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            target_path: optional_any(input, "targetPath", "target_path")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            version: util::optional_string(input, "version")?
                .map(|value| value.trim().to_owned())
                .filter(|value| !value.is_empty()),
            dry_run: util::optional_bool(input, "dryRun")?
                .or(util::optional_bool(input, "dry_run")?),
            session_id: Some(session_id.clone()),
        };
        if let Some(version) = request.version.as_deref() {
            validate_version(version).map_err(|error| ToolError::new(error.to_string()))?;
        }
        let manifest = escape_config::load_workspace_manifest(&ctx.directory)
            .map_err(|error| ToolError::new(format!("WorkspaceManifestError: {error}")))?;
        let plan = resolve_deploy_plan(&manifest, &request)
            .map_err(|error| ToolError::new(error.to_string()))?;
        let jobs = self.jobs()?;
        let store = Arc::clone(&self.runtime.inner.config.store);
        ensure_deploy_executor(
            &jobs,
            Arc::clone(&store),
            Arc::clone(&self.runtime.inner.config.sink),
        );
        let budgets = if budgets_configured(&manifest.budgets) {
            manifest.budgets.clone()
        } else {
            jobs.budgets()
        };
        jobs.preflight_budgets_with(&budgets, "deploy", JobKind::Deploy)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let new_job = plan.new_job(true);
        let metadata = plan.metadata();
        let enqueued = jobs
            .enqueue_with_metadata("deploy".to_owned(), new_job, metadata)
            .await
            .map_err(|error| ToolError::new(error.to_string()))?;
        let row = plan.run_row(&enqueued.id, escape_types::now_millis());
        if let Err(error) = store.save_deploy_run(row).await {
            let _ = jobs.cancel(&enqueued.id).await;
            return Err(ToolError::new(format!(
                "failed to create deploy run: {error}"
            )));
        }
        let released = match jobs.release(&enqueued.id).await {
            Ok(job) => job,
            Err(error) => {
                let _ = jobs.cancel(&enqueued.id).await;
                return Err(ToolError::new(format!(
                    "failed to release deploy job: {error}"
                )));
            }
        };
        let job = jobs.job(&released.id).await.unwrap_or(released);
        Ok(ok_json(json!({ "job": job, "subscribed": true })))
    }
}

fn optional_any(input: &Value, primary: &str, alias: &str) -> Result<Option<String>, ToolError> {
    Ok(match util::optional_string(input, primary)? {
        Some(value) => Some(value),
        None => util::optional_string(input, alias)?,
    })
}
