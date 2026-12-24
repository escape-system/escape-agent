//! Live deploy swap, restart hooks, health gate, verification and rollback.

use escape_jobs::{Job, RunnerResult};
use escape_types::DeployPhase;
use tokio_util::sync::CancellationToken;

use super::plan::DeployPlan as Plan;
use super::setup::{resolve_destination, run_hooks, verify_after_swap};
use super::stage::{self, ArtifactInfo, StagingResult};
use super::{DeployExecutor, swap};

impl DeployExecutor {
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) async fn run_live(
        &self,
        plan: &Plan,
        job: &Job,
        session: Option<&str>,
        directory: &str,
        staging: &StagingResult,
        info: &ArtifactInfo,
        cancel: &CancellationToken,
    ) -> RunnerResult {
        let destination = match resolve_destination(plan, &staging.artifact, info.kind) {
            Ok(destination) => destination,
            Err(error) => {
                return self
                    .rollback(plan, job, session, directory, "swapping", error, None, None)
                    .await;
            }
        };
        let previous_exists = swap::path_exists(&destination);
        let backup = previous_exists.then(|| swap::backup_path_for(&destination, &job.id));
        let backup_text = backup
            .as_ref()
            .map(|path| path.to_string_lossy().into_owned());
        let destination_text = destination.to_string_lossy().into_owned();
        if let Err(error) = self
            .emit_phase(
                plan,
                job,
                session,
                directory,
                DeployPhase::Swapping,
                None,
                Some(&destination_text),
                backup_text.as_deref(),
                None,
            )
            .await
        {
            stage::cleanup_staging(&plan.workspace_root, &job.id);
            return RunnerResult::failure(-1, format!("deploy failed in swapping: {error}"));
        }
        if let Some(backup_path) = &backup
            && let Err(error) = swap::backup_existing(&destination, backup_path)
        {
            return self
                .rollback(
                    plan,
                    job,
                    session,
                    directory,
                    "swapping",
                    error,
                    Some(&destination),
                    Some(backup_path.as_path()),
                )
                .await;
        }
        if let Err(error) = swap::install_staged(&staging.artifact, &destination) {
            return self
                .rollback(
                    plan,
                    job,
                    session,
                    directory,
                    "swapping",
                    error,
                    Some(&destination),
                    backup.as_deref(),
                )
                .await;
        }
        let has_hooks = plan.hooks.stop.is_some() || plan.hooks.start.is_some();
        if has_hooks {
            if let Err(error) = self
                .emit_phase(
                    plan,
                    job,
                    session,
                    directory,
                    DeployPhase::Restarting,
                    None,
                    None,
                    None,
                    None,
                )
                .await
            {
                return self
                    .rollback(
                        plan,
                        job,
                        session,
                        directory,
                        "restarting",
                        error,
                        Some(&destination),
                        backup.as_deref(),
                    )
                    .await;
            }
            if let Err(error) = run_hooks(plan, &plan.workspace_root, cancel).await {
                return self
                    .rollback(
                        plan,
                        job,
                        session,
                        directory,
                        "restarting",
                        error,
                        Some(&destination),
                        backup.as_deref(),
                    )
                    .await;
            }
        }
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
            return self
                .rollback(
                    plan,
                    job,
                    session,
                    directory,
                    "verifying",
                    error,
                    Some(&destination),
                    backup.as_deref(),
                )
                .await;
        }
        if let Err(error) = verify_after_swap(plan, cancel).await {
            return self
                .rollback(
                    plan,
                    job,
                    session,
                    directory,
                    "verifying",
                    error,
                    Some(&destination),
                    backup.as_deref(),
                )
                .await;
        }
        if let Err(error) = self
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
            tracing::error!(
                deploy_job = %job.id,
                %error,
                "deploy succeeded and passed verification live, but failed to emit succeeded phase; returning success to avoid rolling back a healthy binary"
            );
        }
        stage::cleanup_staging(&plan.workspace_root, &job.id);
        RunnerResult::success()
    }
}
