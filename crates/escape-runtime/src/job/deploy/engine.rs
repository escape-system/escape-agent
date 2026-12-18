//! Deploy execution orchestration: pending preflight, staging, swap, verify.

use escape_jobs::{Job, JobKind, RunnerResult, check_budgets};
use escape_types::{DeployPhase, now_millis};
use tokio_util::sync::CancellationToken;

use super::plan::{
    DeployPlan as Plan, request_from_job, resolve_deploy_plan, session_for_job, validate_version,
};
use super::setup::{
    budget_check, budgets_probe_path, fallback_row, fallback_row_for_request, kind_label,
};
use super::stage::{self, ArtifactInfo, StagingResult};
use super::{DeployExecutor, events, verify};

impl DeployExecutor {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_inner(&self, job: &Job, cancel: CancellationToken) -> RunnerResult {
        if job.kind != JobKind::Deploy {
            return RunnerResult::failure(
                -1,
                format!("deploy executor cannot run {} job", kind_label(job.kind)),
            );
        }
        let existing = match self.store.get_deploy_run(&job.id).await {
            Ok(row) => row,
            Err(error) => {
                return RunnerResult::failure(
                    -1,
                    format!("deploy failed in pending: deploy_run read failed: {error}"),
                );
            }
        };
        if let Some(row) = &existing
            && row.phase.is_terminal()
        {
            return RunnerResult::failure(
                -1,
                format!(
                    "deploy run `{}` is already terminal in phase `{}`",
                    row.id,
                    row.phase.as_str()
                ),
            );
        }
        let directory = job.cwd.to_string_lossy().into_owned();
        let request = match request_from_job(job) {
            Ok(request) => request,
            Err(error) => {
                let service_id = existing
                    .as_ref()
                    .map_or_else(|| "unknown".to_owned(), |row| row.service_id.clone());
                let session = session_for_job(job, None);
                let row = existing.unwrap_or_else(|| fallback_row(job, &service_id));
                return self
                    .fail_plan(
                        job,
                        row,
                        &service_id,
                        session.as_deref(),
                        &directory,
                        "pending",
                        error,
                    )
                    .await;
            }
        };
        let service_id_hint = existing
            .as_ref()
            .map_or_else(|| request.service_id.clone(), |row| row.service_id.clone());
        let session = session_for_job(job, Some(&request));
        let manifest = match escape_config::load_workspace_manifest(&job.cwd) {
            Ok(manifest) => manifest,
            Err(error) => {
                let message = format!("workspace manifest error: {error}");
                let row = existing
                    .unwrap_or_else(|| fallback_row_for_request(job, &request, &service_id_hint));
                return self
                    .fail_plan(
                        job,
                        row,
                        &service_id_hint,
                        session.as_deref(),
                        &directory,
                        "pending",
                        message,
                    )
                    .await;
            }
        };
        let plan = match resolve_deploy_plan(&manifest, &request) {
            Ok(plan) => plan,
            Err(error) => {
                let message = error.to_string();
                let row = existing
                    .unwrap_or_else(|| fallback_row_for_request(job, &request, &service_id_hint));
                return self
                    .fail_plan(
                        job,
                        row,
                        &service_id_hint,
                        session.as_deref(),
                        &directory,
                        "pending",
                        message,
                    )
                    .await;
            }
        };
        if let Some(row) = &existing
            && row.phase != DeployPhase::Pending
        {
            return RunnerResult::failure(
                -1,
                format!(
                    "deploy run `{}` is open in phase `{}`; refusing to start a second execution",
                    row.id,
                    row.phase.as_str()
                ),
            );
        }
        let session = plan.session_id.clone().or(session);
        let directory = plan.workspace_root.to_string_lossy().into_owned();
        let row = existing.unwrap_or_else(|| plan.run_row(&job.id, now_millis()));
        if let Err(error) = events::ensure_row(&self.store, &row).await {
            return RunnerResult::failure(-1, format!("deploy failed in pending: {error}"));
        }
        if let Err(error) = self
            .emit_phase(
                &plan,
                job,
                session.as_deref(),
                &directory,
                DeployPhase::Pending,
                None,
                None,
                None,
                None,
            )
            .await
        {
            return RunnerResult::failure(-1, format!("deploy failed in pending: {error}"));
        }
        if cancel.is_cancelled() {
            return self
                .fail_phase(
                    &plan,
                    job,
                    session.as_deref(),
                    &directory,
                    "pending",
                    "deploy cancelled".to_owned(),
                )
                .await;
        }
        if let Some(budgets) = budget_check(&manifest) {
            let path = budgets_probe_path(&manifest, &budgets);
            if let Err(error) = check_budgets(
                &budgets,
                self.probe.as_ref(),
                &path,
                "deploy",
                JobKind::Deploy,
                0,
                0,
            ) {
                return self
                    .fail_phase(
                        &plan,
                        job,
                        session.as_deref(),
                        &directory,
                        "pending",
                        error.to_string(),
                    )
                    .await;
            }
        }
        if let Err(error) = self
            .emit_phase(
                &plan,
                job,
                session.as_deref(),
                &directory,
                DeployPhase::Staging,
                None,
                None,
                None,
                None,
            )
            .await
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return RunnerResult::failure(-1, format!("deploy failed in staging: {error}"));
        }
        if cancel.is_cancelled() {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return self
                .fail_phase(
                    &plan,
                    job,
                    session.as_deref(),
                    &directory,
                    "staging",
                    "deploy cancelled".to_owned(),
                )
                .await;
        }
        let staging = match stage::stage_artifact(&manifest, &plan, &job.id, &cancel).await {
            Ok(staging) => staging,
            Err(error) => {
                stage::cleanup_staging(&plan.workspace_root, &job.id);
                return self
                    .fail_phase(&plan, job, session.as_deref(), &directory, "staging", error)
                    .await;
            }
        };
        if let Err(error) = self
            .emit_phase(
                &plan,
                job,
                session.as_deref(),
                &directory,
                DeployPhase::Staged,
                None,
                None,
                None,
                None,
            )
            .await
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return RunnerResult::failure(-1, format!("deploy failed in staged: {error}"));
        }
        if let Some(version) = plan.version.as_deref()
            && let Err(error) = validate_version(version)
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return self
                .fail_phase(
                    &plan,
                    job,
                    session.as_deref(),
                    &directory,
                    "staged",
                    error.to_string(),
                )
                .await;
        }
        let info = match stage::inspect_staged_artifact(&staging.artifact, &staging.root) {
            Ok(info) => info,
            Err(error) => {
                stage::cleanup_staging(&plan.workspace_root, &job.id);
                return self
                    .fail_phase(&plan, job, session.as_deref(), &directory, "staged", error)
                    .await;
            }
        };
        if let Err(error) = self
            .store
            .update_deploy_phase(
                &job.id,
                escape_store::DeployPhaseUpdate {
                    phase: DeployPhase::Staged,
                    error: None,
                    previous_target_path: None,
                    rollback_path: None,
                    artifact_digest: Some(info.digest.clone()),
                    updated: now_millis(),
                },
            )
            .await
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return self
                .fail_phase(
                    &plan,
                    job,
                    session.as_deref(),
                    &directory,
                    "staged",
                    format!("failed to record artifact digest: {error}"),
                )
                .await;
        }
        if plan.dry_run {
            return self
                .run_dry(
                    &plan,
                    job,
                    session.as_deref(),
                    &directory,
                    &staging,
                    &info,
                    &cancel,
                )
                .await;
        }
        self.run_live(
            &plan,
            job,
            session.as_deref(),
            &directory,
            &staging,
            &info,
            &cancel,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_dry(
        &self,
        plan: &Plan,
        job: &Job,
        session: Option<&str>,
        directory: &str,
        staging: &StagingResult,
        _info: &ArtifactInfo,
        cancel: &CancellationToken,
    ) -> RunnerResult {
        if let Err(error) = self
            .emit_phase(
                plan,
                job,
                session,
                directory,
                DeployPhase::Verifying,
                None,
                None,
                None,
                None,
            )
            .await
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return RunnerResult::failure(-1, format!("deploy failed in verifying: {error}"));
        }
        let verify_root = staging.staged_repo.as_deref().unwrap_or(&plan.repo_root);
        if let Err(error) =
            verify::run_post_deploy_verification(&plan.post_recipes, verify_root, cancel).await
        {
            return self
                .rollback(
                    plan,
                    job,
                    session,
                    directory,
                    "verifying",
                    error,
                    None,
                    None,
                )
                .await;
        }
        match self
            .emit_phase(
                plan,
                job,
                session,
                directory,
                DeployPhase::Succeeded,
                None,
                None,
                None,
                None,
            )
            .await
        {
            Ok(()) => {
                stage::cleanup_staging(&plan.workspace_root, &job.id);
                RunnerResult::success()
            }
            Err(error) => {
                stage::cleanup_staging(&plan.workspace_root, &job.id);
                RunnerResult::failure(-1, format!("deploy failed in succeeded: {error}"))
            }
        }
    }
}
