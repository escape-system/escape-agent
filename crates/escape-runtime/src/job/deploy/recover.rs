//! Boot recovery for open `deploy_run` rows (`docs/34` §6.2.3, §7.4).
//!
//! Phases `swapping`/`restarting`/`verifying`/`rolling_back` restore the
//! recorded backup (or remove a newly swapped target without a previous one)
//! and end in `rolled_back` or `rollback_failed`; `pending`/`staging`/`staged`
//! end in `failed` with the live path untouched. Recovery is idempotent because
//! only open rows are scanned and recovery writes terminal phases.

use std::path::{Path, PathBuf};

use escape_jobs::JobService;
use escape_store::{DeployPhaseUpdate, Store};
use escape_types::{DeployPhase, now_millis};
use serde_json::Value;

use crate::runtime::EventSink;

use super::events;
use super::stage;
use super::swap;

/// Recovers every open deploy run; returns the number of rows processed.
#[allow(clippy::too_many_lines)]
pub async fn recover_deploy_runs(
    store: &Store,
    sink: Option<&dyn EventSink>,
    jobs: Option<&JobService>,
) -> Result<usize, escape_store::StoreError> {
    let open = store.open_deploy_runs().await?;
    let mut recovered = 0_usize;
    for row in open {
        let open_phase = row.phase;
        if open_phase.is_terminal() {
            continue;
        }
        let session = job_session(store, jobs, &row.id).await;
        let root = manifest_root_for(&row.target_path)
            .or_else(|| manifest_root_for(&row.artifact_path))
            .or_else(|| manifest_root_for(&row.repo_id));
        if let Some(root) = &root {
            stage::cleanup_staging(root, &row.id);
        }
        let directory = root
            .as_ref()
            .map(|root| root.to_string_lossy().into_owned())
            .unwrap_or_default();
        match open_phase {
            DeployPhase::Pending | DeployPhase::Staging | DeployPhase::Staged => {
                let error = format!(
                    "interrupted during {} phase before live swap; recovered on boot",
                    open_phase.as_str()
                );
                events::persist_and_emit(
                    store,
                    sink,
                    &row.id,
                    &row.service_id,
                    session.as_deref(),
                    &directory,
                    DeployPhase::Failed,
                    Some(&error),
                    None,
                    None,
                    None,
                )
                .await?;
                fail_job(
                    jobs,
                    &row.id,
                    format!(
                        "deploy failed in {}: {error}; recovered on boot",
                        open_phase.as_str()
                    ),
                )
                .await;
            }
            DeployPhase::Swapping
            | DeployPhase::Restarting
            | DeployPhase::Verifying
            | DeployPhase::RollingBack => {
                let reason = row.error.clone().unwrap_or_else(|| {
                    format!(
                        "interrupted during {} phase; recovered on boot",
                        open_phase.as_str()
                    )
                });
                let rollback_error = format!("{}: {reason}", open_phase.as_str());
                events::persist_and_emit(
                    store,
                    sink,
                    &row.id,
                    &row.service_id,
                    session.as_deref(),
                    &directory,
                    DeployPhase::RollingBack,
                    Some(&rollback_error),
                    None,
                    None,
                    None,
                )
                .await?;
                let backup = row.rollback_path.as_deref().map(PathBuf::from);
                let destination = row
                    .previous_target_path
                    .as_deref()
                    .map(PathBuf::from)
                    .or_else(|| {
                        backup
                            .as_deref()
                            .and_then(|backup| swap::destination_from_backup(backup, &row.id))
                    });
                let restore = match (backup.as_deref(), destination.as_deref()) {
                    (Some(_), None) => {
                        Err("rollback backup exists but destination path is unknown".to_owned())
                    }
                    (Some(backup), Some(destination)) => {
                        swap::restore_previous(destination, Some(backup))
                    }
                    (None, Some(destination)) => swap::restore_previous(destination, None),
                    (None, None) => Ok(()),
                };
                match restore {
                    Ok(()) => {
                        events::persist_and_emit(
                            store,
                            sink,
                            &row.id,
                            &row.service_id,
                            session.as_deref(),
                            &directory,
                            DeployPhase::RolledBack,
                            Some(&rollback_error),
                            None,
                            None,
                            None,
                        )
                        .await?;
                        fail_job(
                            jobs,
                            &row.id,
                            format!(
                                "deploy failed in {}: {reason}; rolled back on boot",
                                open_phase.as_str()
                            ),
                        )
                        .await;
                    }
                    Err(critical) => {
                        let error = format!(
                            "rollback failed on boot: {critical}; deploy failed in {}: {reason}",
                            open_phase.as_str()
                        );
                        events::persist_and_emit(
                            store,
                            sink,
                            &row.id,
                            &row.service_id,
                            session.as_deref(),
                            &directory,
                            DeployPhase::RollbackFailed,
                            Some(&error),
                            None,
                            None,
                            None,
                        )
                        .await?;
                        fail_job(
                            jobs,
                            &row.id,
                            format!(
                                "deploy failed in {}: {reason}; rollback_failed: {critical}",
                                open_phase.as_str()
                            ),
                        )
                        .await;
                    }
                }
            }
            DeployPhase::Succeeded
            | DeployPhase::Failed
            | DeployPhase::RolledBack
            | DeployPhase::RollbackFailed => {}
        }
        recovered += 1;
    }
    Ok(recovered)
}

/// Refreshes an open deploy run row directly if recovery must stop early.
pub async fn mark_deploy_run(
    store: &Store,
    id: &str,
    phase: DeployPhase,
    error: Option<&str>,
) -> Result<(), escape_store::StoreError> {
    let _ = store
        .update_deploy_phase(
            id,
            DeployPhaseUpdate {
                phase,
                error: error.map(str::to_owned),
                previous_target_path: None,
                rollback_path: None,
                artifact_digest: None,
                updated: now_millis(),
            },
        )
        .await?;
    Ok(())
}

async fn fail_job(jobs: Option<&JobService>, id: &str, message: String) {
    if let Some(jobs) = jobs
        && let Err(error) = jobs.fail_job(id, message).await
        && !matches!(error, escape_jobs::JobError::UnknownJob(_))
    {
        tracing::warn!(job = %id, %error, "deploy recovery could not update job state");
    }
}

async fn job_session(store: &Store, jobs: Option<&JobService>, job_id: &str) -> Option<String> {
    if let Some(jobs) = jobs
        && let Some(job) = jobs.job(job_id).await
    {
        return job
            .notify_session_id
            .or(job.owner_session)
            .map(|session| session.trim().to_owned())
            .filter(|session| !session.is_empty());
    }
    let values = store.jobs_all().await.ok()?;
    for value in values {
        if value.get("id").and_then(Value::as_str) != Some(job_id) {
            continue;
        }
        return value
            .get("notifySessionId")
            .and_then(Value::as_str)
            .or_else(|| value.get("ownerSession").and_then(Value::as_str))
            .map(str::trim)
            .filter(|session| !session.is_empty())
            .map(str::to_owned);
    }
    None
}

fn manifest_root_for(raw: &str) -> Option<PathBuf> {
    let path = Path::new(raw.trim());
    if raw.trim().is_empty() {
        return None;
    }
    let mut directory = match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_dir() => path.parent()?.to_path_buf(),
        _ => path.to_path_buf(),
    };
    loop {
        if directory
            .join(".escape-agent")
            .join("workspace.json")
            .is_file()
        {
            return Some(directory);
        }
        if !directory.pop() {
            return None;
        }
    }
}
