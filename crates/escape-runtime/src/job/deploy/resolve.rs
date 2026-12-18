//! Repo/artifact/target/recipe resolution helpers for deploy planning.

use std::path::{Path, PathBuf};

use escape_config::{WorkspaceManifest, WorkspaceService};
use escape_types::VerificationRecipe;

use super::paths::{is_database_path, normalize_abs};
use super::plan::{DeployPlanError, DeployRequest};

pub(super) fn resolve_repo(
    manifest: &WorkspaceManifest,
    request: &DeployRequest,
    service: &WorkspaceService,
) -> Result<(String, PathBuf), DeployPlanError> {
    let service_repo = service.repo_id.trim();
    let requested = request
        .repo_id
        .as_deref()
        .map(str::trim)
        .filter(|repo| !repo.is_empty());
    if let Some(requested) = requested {
        if manifest.repo(requested).is_none() {
            return Err(DeployPlanError::RepoNotFound(requested.to_owned()));
        }
        if requested != service_repo {
            return Err(DeployPlanError::Invalid(format!(
                "service `{}` belongs to repository `{service_repo}`, not `{requested}`",
                service.id
            )));
        }
    }
    if service_repo.is_empty() {
        return Err(DeployPlanError::Invalid(format!(
            "service `{}` has no repoID",
            service.id
        )));
    }
    let root = manifest
        .resolve_repo_root(service_repo)
        .ok_or_else(|| DeployPlanError::RepoNotFound(service_repo.to_owned()))?;
    Ok((service_repo.to_owned(), normalize_abs(&root)))
}

pub(super) fn resolve_artifact(
    repo_root: &Path,
    raw: &str,
) -> Result<(PathBuf, PathBuf), DeployPlanError> {
    let raw = raw.trim();
    let candidate = Path::new(raw);
    let resolved = if candidate.is_absolute() {
        normalize_abs(candidate)
    } else {
        normalize_abs(&repo_root.join(candidate))
    };
    if resolved == repo_root || !resolved.starts_with(repo_root) {
        return Err(DeployPlanError::Invalid(format!(
            "artifactPath `{raw}` is outside repository root `{}`",
            repo_root.display()
        )));
    }
    if is_database_path(&resolved) {
        return Err(DeployPlanError::Invalid(format!(
            "artifactPath `{raw}` targets a database/WAL/SHM path"
        )));
    }
    let relative = resolved
        .strip_prefix(repo_root)
        .map(Path::to_path_buf)
        .unwrap_or_default();
    Ok((resolved, relative))
}

pub(super) fn resolve_target(
    manifest: &WorkspaceManifest,
    service: &WorkspaceService,
    live_path: &Path,
    raw: &str,
) -> Result<PathBuf, DeployPlanError> {
    let raw = raw.trim();
    let candidate = Path::new(raw);
    let resolved = if candidate.is_absolute() {
        normalize_abs(candidate)
    } else {
        normalize_abs(&manifest.root.join(candidate))
    };
    if !resolved.starts_with(&manifest.root) {
        return Err(DeployPlanError::Invalid(format!(
            "targetPath `{raw}` escapes workspace root `{}`",
            manifest.root.display()
        )));
    }
    if is_database_path(&resolved) {
        return Err(DeployPlanError::Invalid(format!(
            "targetPath `{raw}` targets a database/WAL/SHM path"
        )));
    }
    let inside_live = resolved == live_path || resolved.starts_with(live_path);
    let matches_live = manifest
        .live_paths
        .iter()
        .any(|pattern| live_pattern_matches(manifest, &resolved, pattern));
    if !inside_live && !matches_live {
        return Err(DeployPlanError::Invalid(format!(
            "targetPath `{raw}` must resolve inside service livePath `{}` or a manifest livePaths entry",
            service.live_path
        )));
    }
    Ok(resolved)
}

fn live_pattern_matches(manifest: &WorkspaceManifest, path: &Path, pattern: &str) -> bool {
    let root = manifest.root.to_string_lossy();
    let candidate = path.to_string_lossy();
    if escape_tools::capability::path_matches_glob(&root, &candidate, pattern) {
        return true;
    }
    let has_glob = pattern.contains('*') || pattern.contains('?') || pattern.contains('[');
    if !has_glob {
        let base = manifest.resolve_workspace_path(pattern);
        if path == base || path.starts_with(&base) {
            return true;
        }
    }
    false
}

pub(super) fn resolve_recipes(
    manifest: &WorkspaceManifest,
    repo_id: &str,
    recipe_id: Option<&str>,
) -> Result<(Option<VerificationRecipe>, Vec<VerificationRecipe>), DeployPlanError> {
    let effective = manifest.effective_recipes_for_repo(repo_id);
    let staging = match recipe_id {
        Some(raw) => {
            let id = raw.trim();
            if id.is_empty() {
                return Err(DeployPlanError::Invalid(
                    "recipeID must not be empty".to_owned(),
                ));
            }
            let recipe = effective
                .iter()
                .find(|recipe| recipe.id.trim() == id)
                .cloned()
                .ok_or_else(|| {
                    DeployPlanError::Invalid(format!(
                        "unknown deploy recipe `{id}` for repository `{repo_id}`"
                    ))
                })?;
            Some(recipe)
        }
        None => None,
    };
    let staging_id = staging.as_ref().map(|recipe| recipe.id.trim().to_owned());
    let post = effective
        .iter()
        .filter(|recipe| staging_id.as_deref() != Some(recipe.id.trim()))
        .cloned()
        .collect();
    Ok((staging, post))
}
