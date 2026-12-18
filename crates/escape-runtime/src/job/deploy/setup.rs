//! Deploy path resolution, fallback rows, budget sampling and hooks/verify.

use std::path::{Path, PathBuf};

use escape_config::WorkspaceManifest;
use escape_jobs::{Job, JobKind, probe_path};
use escape_store::DeployRunRow;
use escape_types::{DeployPhase, now_millis};
use tokio_util::sync::CancellationToken;

use super::health;
use super::paths::normalize_abs;
use super::plan::{DeployPlan as Plan, DeployRequest, is_database_path};
use super::process;
use super::stage::ArtifactKind;
use super::swap;
use super::verify;

/// Hook timeout for service stop/start commands (ms).
pub(super) const HOOK_TIMEOUT_MS: u64 = 60_000;

pub(super) fn kind_label(kind: JobKind) -> &'static str {
    match kind {
        JobKind::Command => "command",
        JobKind::Prompt => "prompt",
        JobKind::Restart => "restart",
        JobKind::Deploy => "deploy",
    }
}

pub(super) fn fallback_row(job: &Job, service_id: &str) -> DeployRunRow {
    let now = now_millis();
    DeployRunRow {
        id: job.id.clone(),
        service_id: if service_id.trim().is_empty() {
            "unknown".to_owned()
        } else {
            service_id.to_owned()
        },
        repo_id: "unknown".to_owned(),
        artifact_path: if job.command.trim().is_empty() {
            "unknown".to_owned()
        } else {
            job.command.clone()
        },
        target_path: job.cwd.to_string_lossy().into_owned(),
        artifact_digest: String::new(),
        previous_target_path: None,
        rollback_path: None,
        phase: DeployPhase::Pending,
        error: None,
        created: now,
        updated: now,
    }
}

pub(super) fn fallback_row_for_request(
    job: &Job,
    request: &DeployRequest,
    service_id: &str,
) -> DeployRunRow {
    let mut row = fallback_row(job, service_id);
    if let Some(repo) = request
        .repo_id
        .as_deref()
        .filter(|repo| !repo.trim().is_empty())
    {
        repo.trim().clone_into(&mut row.repo_id);
    }
    if let Some(artifact) = request
        .artifact_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
    {
        artifact.trim().clone_into(&mut row.artifact_path);
    }
    if let Some(target) = request
        .target_path
        .as_deref()
        .filter(|path| !path.trim().is_empty())
    {
        target.trim().clone_into(&mut row.target_path);
    }
    row
}

pub(super) fn budget_check(
    manifest: &WorkspaceManifest,
) -> Option<escape_config::WorkspaceBudgets> {
    escape_jobs::budgets_configured(&manifest.budgets).then(|| manifest.budgets.clone())
}

pub(super) fn budgets_probe_path(
    manifest: &WorkspaceManifest,
    budgets: &escape_config::WorkspaceBudgets,
) -> PathBuf {
    if let Some(target) = budgets.target_dir.as_deref() {
        let resolved = manifest.resolve_workspace_path(target);
        if resolved.exists() {
            return resolved;
        }
    }
    let fallback = escape_config::WorkspaceBudgets {
        target_dir: None,
        ..budgets.clone()
    };
    probe_path(&fallback)
}

pub(super) fn resolve_destination(
    plan: &Plan,
    staged_artifact: &Path,
    kind: ArtifactKind,
) -> Result<PathBuf, String> {
    let target = &plan.target_path;
    let target_meta = std::fs::symlink_metadata(target).ok();
    let destination = match kind {
        ArtifactKind::File => {
            let file_name = staged_artifact
                .file_name()
                .ok_or_else(|| "staged artifact has no file name".to_owned())?;
            let joins_target_dir = target_meta
                .as_ref()
                .is_some_and(|meta| meta.file_type().is_dir())
                || (target_meta.is_none() && target == &plan.live_path);
            if joins_target_dir {
                target.join(file_name)
            } else {
                target.clone()
            }
        }
        ArtifactKind::Dir => {
            if let Some(meta) = &target_meta {
                if meta.file_type().is_symlink() {
                    return Err(format!(
                        "target `{}` is a symlink and cannot be replaced by a directory",
                        target.display()
                    ));
                }
                if !meta.is_dir() {
                    return Err(format!(
                        "cannot deploy a directory artifact onto file target `{}`",
                        target.display()
                    ));
                }
                if swap::directory_contains_database(target)? {
                    return Err(format!(
                        "refusing to replace directory `{}` containing database/WAL/SHM files",
                        target.display()
                    ));
                }
            }
            target.clone()
        }
    };
    if is_database_path(&destination) {
        return Err(format!(
            "destination `{}` targets a database/WAL/SHM path",
            destination.display()
        ));
    }
    if let Ok(meta) = std::fs::symlink_metadata(&destination)
        && meta.file_type().is_dir()
        && swap::directory_contains_database(&destination)?
    {
        return Err(format!(
            "refusing to replace destination `{}` containing database/WAL/SHM files",
            destination.display()
        ));
    }
    Ok(normalize_abs(&destination))
}

pub(super) async fn run_hooks(
    plan: &Plan,
    cwd: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if let Some(stop) = plan.hooks.stop.as_deref() {
        process::run_shell(stop, cwd, None, HOOK_TIMEOUT_MS, cancel)
            .await
            .map_err(|error| format!("stop hook failed: {error}"))?;
    }
    if let Some(start) = plan.hooks.start.as_deref() {
        process::run_shell(start, cwd, None, HOOK_TIMEOUT_MS, cancel)
            .await
            .map_err(|error| format!("start hook failed: {error}"))?;
    }
    Ok(())
}

pub(super) async fn verify_after_swap(
    plan: &Plan,
    cancel: &CancellationToken,
) -> Result<(), String> {
    if let Some(health) = &plan.health {
        health::run_health_gate(health, &plan.workspace_root, cancel).await?;
    }
    verify::run_post_deploy_verification(&plan.post_recipes, &plan.repo_root, cancel).await
}

/// Registers the real executor when the host has not attached one yet.
pub fn ensure_deploy_executor(
    jobs: &std::sync::Arc<escape_jobs::JobService>,
    store: std::sync::Arc<escape_store::Store>,
    sink: std::sync::Arc<dyn crate::runtime::EventSink>,
) {
    if !jobs.has_deploy_runner() {
        jobs.set_deploy_runner(std::sync::Arc::new(super::DeployExecutor::new(store, sink)));
    }
}
