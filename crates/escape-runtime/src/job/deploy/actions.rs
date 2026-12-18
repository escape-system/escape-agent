//! Deploy failure/rollback actions and phase persistence helpers.

use std::path::Path;

use std::sync::atomic::Ordering;

use escape_jobs::{Job, RunnerResult};
use escape_store::DeployRunRow;
use escape_types::DeployPhase;
use tokio_util::sync::CancellationToken;

use super::DeployExecutor;
use super::events;
use super::plan::DeployPlan as Plan;
use super::setup::run_hooks;
use super::stage;
use super::swap;

pub(super) fn phase_error(phase: &str, reason: &str) -> String {
    format!("{phase}: {reason}")
}

impl DeployExecutor {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn rollback(
        &self,
        plan: &Plan,
        job: &Job,
        session: Option<&str>,
        directory: &str,
        failure_phase: &str,
        reason: String,
        destination: Option<&Path>,
        backup: Option<&Path>,
    ) -> RunnerResult {
        let rollback_reason = phase_error(failure_phase, &reason);
        if let Err(error) = self
            .emit_phase(
                plan,
                job,
                session,
                directory,
                DeployPhase::RollingBack,
                Some(&rollback_reason),
                None,
                None,
                None,
            )
            .await
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return RunnerResult::failure(
                -1,
                format!("deploy failed in {failure_phase}: {reason}; rollback_failed: {error}"),
            );
        }
        let has_hooks = plan.hooks.stop.is_some() || plan.hooks.start.is_some();
        if has_hooks && matches!(failure_phase, "restarting" | "verifying") {
            let _ = run_hooks(plan, &plan.workspace_root, &CancellationToken::new()).await;
        }
        let restore = if self.fail_rollback.load(Ordering::SeqCst) {
            Err("injected rollback failure".to_owned())
        } else {
            match (destination, backup) {
                (Some(destination), backup) => swap::restore_previous(destination, backup),
                (None, _) => Ok(()),
            }
        };
        match restore {
            Ok(()) => {
                let rolled_error = format!("{failure_phase}: {reason}");
                let _ = self
                    .emit_phase(
                        plan,
                        job,
                        session,
                        directory,
                        DeployPhase::RolledBack,
                        Some(&rolled_error),
                        None,
                        None,
                        None,
                    )
                    .await;
                stage::cleanup_staging(&plan.workspace_root, &job.id);
                RunnerResult::failure(
                    -1,
                    format!("deploy failed in {failure_phase}: {reason}; rolled back"),
                )
            }
            Err(critical) => {
                let error = format!(
                    "rollback failed: {critical}; deploy failed in {failure_phase}: {reason}"
                );
                let _ = self
                    .emit_phase(
                        plan,
                        job,
                        session,
                        directory,
                        DeployPhase::RollbackFailed,
                        Some(&error),
                        None,
                        None,
                        None,
                    )
                    .await;
                RunnerResult::failure(
                    -1,
                    format!(
                        "deploy failed in {failure_phase}: {reason}; rollback_failed: {critical}"
                    ),
                )
            }
        }
    }

    pub(super) async fn fail_phase(
        &self,
        plan: &Plan,
        job: &Job,
        session: Option<&str>,
        directory: &str,
        phase: &str,
        reason: String,
    ) -> RunnerResult {
        let _ = self
            .emit_phase(
                plan,
                job,
                session,
                directory,
                DeployPhase::Failed,
                Some(&reason),
                None,
                None,
                None,
            )
            .await;
        RunnerResult::failure(-1, format!("deploy failed in {phase}: {reason}"))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn fail_plan(
        &self,
        job: &Job,
        row: DeployRunRow,
        service_id: &str,
        session: Option<&str>,
        directory: &str,
        phase: &str,
        reason: String,
    ) -> RunnerResult {
        let error = format!("{phase}: {reason}");
        if let Ok(Some(current)) = self.store.get_deploy_run(&job.id).await
            && current.phase != DeployPhase::Pending
        {
            return RunnerResult::failure(
                -1,
                format!(
                    "deploy run `{}` is open in phase `{}`; awaiting recovery",
                    current.id,
                    current.phase.as_str()
                ),
            );
        }
        let _ = self.store.save_deploy_run(row.clone()).await;
        let _ = events::persist_and_emit(
            &self.store,
            self.sink(),
            &job.id,
            service_id,
            session,
            directory,
            DeployPhase::Pending,
            None,
            None,
            None,
            None,
        )
        .await;
        let _ = events::persist_and_emit(
            &self.store,
            self.sink(),
            &job.id,
            service_id,
            session,
            directory,
            DeployPhase::Failed,
            Some(&error),
            None,
            None,
            None,
        )
        .await;
        RunnerResult::failure(-1, format!("deploy failed in {phase}: {reason}"))
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) async fn emit_phase(
        &self,
        plan: &Plan,
        job: &Job,
        session: Option<&str>,
        directory: &str,
        phase: DeployPhase,
        error: Option<&str>,
        previous_target_path: Option<&str>,
        rollback_path: Option<&str>,
        artifact_digest: Option<&str>,
    ) -> Result<(), String> {
        let updated = events::persist_and_emit(
            &self.store,
            self.sink(),
            &job.id,
            &plan.service_id,
            session,
            directory,
            phase,
            error,
            previous_target_path,
            rollback_path,
            artifact_digest,
        )
        .await
        .map_err(|error| format!("deploy_run update failed: {error}"))?;
        if !updated {
            return Err(format!("deploy_run row for job `{}` is missing", job.id));
        }
        Ok(())
    }
}
