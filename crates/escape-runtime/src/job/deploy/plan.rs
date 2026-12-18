//! Deploy request wire shape, workspace preflight planning and path safety
//! (`docs/34-mission-runtime.md` §6.2).

use std::path::PathBuf;

use escape_config::{ServiceHealth, ServiceHooks, WorkspaceManifest};
use escape_jobs::NewJob;
use escape_store::DeployRunRow;
use escape_types::{DeployPhase, VerificationRecipe};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub use super::paths::is_database_path;
use super::resolve::{resolve_artifact, resolve_recipes, resolve_repo, resolve_target};

/// Request body/tool input for `POST /api/job/deploy` and `job action:"deploy"`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeployRequest {
    /// Target service id from the workspace manifest.
    #[serde(rename = "serviceID")]
    pub service_id: String,
    /// Repository id override (must match the service's repository).
    #[serde(rename = "repoID", default, skip_serializing_if = "Option::is_none")]
    pub repo_id: Option<String>,
    /// Staging recipe id; when set the recipe builds the artifact in a copy.
    #[serde(rename = "recipeID", default, skip_serializing_if = "Option::is_none")]
    pub recipe_id: Option<String>,
    /// Artifact path relative to the repository root (overrides service).
    #[serde(
        rename = "artifactPath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub artifact_path: Option<String>,
    /// Live target override (must stay inside service livePath/livePaths).
    #[serde(
        rename = "targetPath",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub target_path: Option<String>,
    /// Optional release version `[A-Za-z0-9._+-]{1,128}`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    /// Run staging and verification without swapping the live target.
    #[serde(rename = "dryRun", default, skip_serializing_if = "Option::is_none")]
    pub dry_run: Option<bool>,
    /// Optional session id resolved by the HTTP route / tool.
    #[serde(rename = "sessionID", default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
}

/// Preflight/planning failure mapped to HTTP 404/409 or tool errors.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum DeployPlanError {
    /// Unknown service id in a present manifest.
    #[error("service `{0}` was not found in the workspace manifest")]
    ServiceNotFound(String),
    /// Unknown repository id in a present manifest.
    #[error("repository `{0}` was not found in the workspace manifest")]
    RepoNotFound(String),
    /// Invalid/unconfigured deploy request (conflict).
    #[error("{0}")]
    Invalid(String),
}

/// Fully resolved deploy plan shared by the route, tool and executor.
#[derive(Debug, Clone)]
pub struct DeployPlan {
    /// Normalized request (resolved service/repo ids, trimmed paths/version).
    pub request: DeployRequest,
    /// Workspace root (parent of `.escape-agent`).
    pub workspace_root: PathBuf,
    /// Resolved repository id.
    pub repo_id: String,
    /// Resolved repository root.
    pub repo_root: PathBuf,
    /// Resolved service id.
    pub service_id: String,
    /// Resolved service live path.
    pub live_path: PathBuf,
    /// Resolved target override (or service livePath when omitted).
    pub target_path: PathBuf,
    /// Artifact source path resolved against the repository root.
    pub artifact_source: PathBuf,
    /// Artifact path relative to the repository root (no `..`).
    pub artifact_rel: PathBuf,
    /// Optional staging/build recipe.
    pub recipe: Option<VerificationRecipe>,
    /// Post-deploy verification recipes excluding the staging recipe.
    pub post_recipes: Vec<VerificationRecipe>,
    /// Canonical service stop/start hooks.
    pub hooks: ServiceHooks,
    /// Optional health gate.
    pub health: Option<ServiceHealth>,
    /// Validated version, when provided.
    pub version: Option<String>,
    /// Dry-run mode.
    pub dry_run: bool,
    /// Resolved session id, when any.
    pub session_id: Option<String>,
}

/// Parses the deploy request attached to a job's `metadata.deploy`.
pub fn request_from_job(job: &escape_jobs::Job) -> Result<DeployRequest, String> {
    let value = job
        .metadata
        .as_ref()
        .and_then(|metadata| metadata.get("deploy"))
        .ok_or_else(|| "deploy job metadata is missing `deploy` request".to_owned())?;
    serde_json::from_value(value.clone())
        .map_err(|error| format!("invalid deploy request: {error}"))
}

/// Session id associated with a deploy job (request, notify target, owner).
#[must_use]
pub fn session_for_job(job: &escape_jobs::Job, request: Option<&DeployRequest>) -> Option<String> {
    request
        .and_then(|request| request.session_id.as_deref())
        .or(job.notify_session_id.as_deref())
        .or(job.owner_session.as_deref())
        .map(str::trim)
        .filter(|session| !session.is_empty())
        .map(str::to_owned)
}

impl DeployPlan {
    /// New held/unheld `JobKind::Deploy` job ready for enqueue.
    #[must_use]
    pub fn new_job(&self, hold: bool) -> NewJob {
        let dry_suffix = if self.dry_run { " --dry-run" } else { "" };
        let label_suffix = if self.dry_run { " (dry run)" } else { "" };
        NewJob {
            kind: escape_jobs::JobKind::Deploy,
            command: format!("deploy {}{dry_suffix}", self.service_id),
            cwd: self.workspace_root.clone(),
            priority: 0,
            owner_session: self.session_id.clone(),
            notify_session_id: self.session_id.clone(),
            notify_on_finish: true,
            prompt: None,
            reason: self.dry_run.then(|| "dry run".to_owned()),
            label: Some(format!("deploy {}{label_suffix}", self.service_id)),
            tree_rev: None,
            depends_on: Vec::new(),
            hold,
            schedule: None,
        }
    }

    /// Opaque job metadata carrying the normalized deploy request.
    #[must_use]
    pub fn metadata(&self) -> Value {
        json!({ "deploy": self.request })
    }

    /// Initial `deploy_run` row for a created job id.
    #[must_use]
    pub fn run_row(&self, job_id: &str, now: i64) -> DeployRunRow {
        DeployRunRow {
            id: job_id.to_owned(),
            service_id: self.service_id.clone(),
            repo_id: self.repo_id.clone(),
            artifact_path: self.artifact_source.to_string_lossy().into_owned(),
            target_path: self.target_path.to_string_lossy().into_owned(),
            artifact_digest: String::new(),
            previous_target_path: None,
            rollback_path: None,
            phase: DeployPhase::Pending,
            error: None,
            created: now,
            updated: now,
        }
    }
}

/// Validates and resolves `request` against the strict workspace manifest.
#[allow(clippy::too_many_lines)]
pub fn resolve_deploy_plan(
    manifest: &WorkspaceManifest,
    request: &DeployRequest,
) -> Result<DeployPlan, DeployPlanError> {
    if !manifest.present() {
        return Err(DeployPlanError::Invalid(
            "workspace manifest is not configured (missing .escape-agent/workspace.json)"
                .to_owned(),
        ));
    }
    let service_id = request.service_id.trim();
    if service_id.is_empty() {
        return Err(DeployPlanError::Invalid(
            "serviceID must not be empty".to_owned(),
        ));
    }
    let service = manifest
        .service(service_id)
        .ok_or_else(|| DeployPlanError::ServiceNotFound(service_id.to_owned()))?;
    let live_raw = service.live_path.trim();
    if live_raw.is_empty() {
        return Err(DeployPlanError::Invalid(format!(
            "service `{service_id}` has no livePath"
        )));
    }
    let live_path = manifest.resolve_service_live_path(service);
    let (repo_id, repo_root) = resolve_repo(manifest, request, service)?;
    let artifact_raw = request
        .artifact_path
        .as_deref()
        .map(str::trim)
        .filter(|raw| !raw.is_empty())
        .or_else(|| {
            service
                .artifact_path
                .as_deref()
                .map(str::trim)
                .filter(|raw| !raw.is_empty())
        })
        .ok_or_else(|| {
            DeployPlanError::Invalid(format!(
                "service `{service_id}` has no artifactPath and the request omitted `artifactPath`"
            ))
        })?;
    if request
        .artifact_path
        .as_deref()
        .is_some_and(|raw| raw.trim().is_empty())
    {
        return Err(DeployPlanError::Invalid(
            "artifactPath must not be empty".to_owned(),
        ));
    }
    let (artifact_source, artifact_rel) = resolve_artifact(&repo_root, artifact_raw)?;
    let target_path = match request.target_path.as_deref() {
        Some(raw) => {
            if raw.trim().is_empty() {
                return Err(DeployPlanError::Invalid(
                    "targetPath must not be empty".to_owned(),
                ));
            }
            resolve_target(manifest, service, &live_path, raw)?
        }
        None => live_path.clone(),
    };
    let (recipe, post_recipes) = resolve_recipes(manifest, &repo_id, request.recipe_id.as_deref())?;
    let version = request.version.as_deref().map(|raw| raw.trim().to_owned());
    let session_id = request
        .session_id
        .as_deref()
        .map(str::trim)
        .filter(|session| !session.is_empty())
        .map(str::to_owned);
    let mut normalized = request.clone();
    normalized.service_id.clone_from(&service.id);
    normalized.repo_id = Some(repo_id.clone());
    normalized.recipe_id = recipe.as_ref().map(|recipe| recipe.id.clone());
    normalized.artifact_path = Some(artifact_raw.to_owned());
    normalized.target_path = request
        .target_path
        .as_deref()
        .map(|raw| raw.trim().to_owned());
    normalized.version.clone_from(&version);
    normalized.session_id.clone_from(&session_id);
    Ok(DeployPlan {
        request: normalized,
        workspace_root: manifest.root.clone(),
        repo_id,
        repo_root,
        service_id: service.id.clone(),
        live_path,
        target_path,
        artifact_source,
        artifact_rel,
        recipe,
        post_recipes,
        hooks: service.effective_hooks(),
        health: service.health.clone(),
        version,
        dry_run: request.dry_run.unwrap_or(false),
        session_id,
    })
}

/// Validates the version syntax `[A-Za-z0-9._+-]{1,128}` and returns the trimmed value.
pub fn validate_version(raw: &str) -> Result<String, DeployPlanError> {
    let value = raw.trim();
    let valid = !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'+' | b'-'));
    if valid {
        Ok(value.to_owned())
    } else {
        Err(DeployPlanError::Invalid(format!(
            "invalid deploy version `{raw}`: expected 1-128 characters in [A-Za-z0-9._+-]"
        )))
    }
}
