//! Isolated staging copy, recipe build and staged artifact validation/digest.

use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

use escape_config::WorkspaceManifest;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::copy::{copy_file, copy_tree};
use super::paths::recipe_cwd;
use super::plan::{DeployPlan, is_database_path};
use super::process::run_shell;

/// Artifact shape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ArtifactKind {
    File,
    Dir,
}

/// Result of staging an artifact in the isolated workspace temp dir.
#[derive(Debug, Clone)]
pub(super) struct StagingResult {
    pub root: PathBuf,
    pub artifact: PathBuf,
    pub staged_repo: Option<PathBuf>,
}

/// Staged artifact metadata validated in the `staged` phase.
#[derive(Debug, Clone)]
pub(super) struct ArtifactInfo {
    pub kind: ArtifactKind,
    pub digest: String,
}

/// Deterministic isolated staging root under the workspace temp dir.
#[must_use]
pub(super) fn staging_root(workspace_root: &Path, job_id: &str) -> PathBuf {
    workspace_root
        .join(".escape-agent")
        .join("deploy-staging")
        .join(job_id)
}

/// Removes staging leftovers for `job_id` (best effort).
pub(super) fn cleanup_staging(workspace_root: &Path, job_id: &str) {
    let root = staging_root(workspace_root, job_id);
    let _ = std::fs::remove_dir_all(root);
}

/// Stages the artifact: builds via the recipe in a copied repo tree or copies
/// the resolved artifact file/directory into the staging root.
#[allow(clippy::too_many_lines)]
pub(super) async fn stage_artifact(
    manifest: &WorkspaceManifest,
    plan: &DeployPlan,
    job_id: &str,
    cancel: &CancellationToken,
) -> Result<StagingResult, String> {
    if cancel.is_cancelled() {
        return Err("deploy cancelled".to_owned());
    }
    let root = staging_root(&plan.workspace_root, job_id);
    if root.exists() {
        std::fs::remove_dir_all(&root)
            .map_err(|error| format!("cannot clear staging root `{}`: {error}", root.display()))?;
    }
    std::fs::create_dir_all(&root)
        .map_err(|error| format!("cannot create staging root `{}`: {error}", root.display()))?;
    let result = if let Some(recipe) = &plan.recipe {
        stage_with_recipe(manifest, plan, recipe, &root, cancel).await
    } else {
        stage_artifact_copy(plan, &root)
    };
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&root);
    }
    result
}

async fn stage_with_recipe(
    manifest: &WorkspaceManifest,
    plan: &DeployPlan,
    recipe: &escape_types::VerificationRecipe,
    root: &Path,
    cancel: &CancellationToken,
) -> Result<StagingResult, String> {
    let staged_repo = root.join("repo");
    copy_tree(
        &plan.repo_root,
        &staged_repo,
        Some(manifest),
        &plan.repo_root,
    )?;
    let cwd = recipe_cwd(&staged_repo, recipe.cwd.as_deref())?;
    run_shell(
        &recipe.command,
        &cwd,
        recipe.env.as_ref(),
        recipe.timeout_ms_or_default(),
        cancel,
    )
    .await
    .map_err(|error| format!("staging recipe `{}` failed: {error}", recipe.id))?;
    let artifact = staged_repo.join(&plan.artifact_rel);
    if std::fs::symlink_metadata(&artifact).is_err() {
        return Err(format!(
            "staging recipe `{}` did not produce artifact `{}`",
            recipe.id,
            plan.artifact_rel.display()
        ));
    }
    Ok(StagingResult {
        root: root.to_path_buf(),
        artifact,
        staged_repo: Some(staged_repo),
    })
}

fn stage_artifact_copy(plan: &DeployPlan, root: &Path) -> Result<StagingResult, String> {
    let source = &plan.artifact_source;
    let meta = std::fs::symlink_metadata(source)
        .map_err(|error| format!("artifact `{}` is unavailable: {error}", source.display()))?;
    let canonical_source = std::fs::canonicalize(source).map_err(|error| {
        format!(
            "artifact `{}` cannot be resolved: {error}",
            source.display()
        )
    })?;
    let canonical_repo = std::fs::canonicalize(&plan.repo_root).map_err(|error| {
        format!(
            "repository root `{}` cannot be resolved: {error}",
            plan.repo_root.display()
        )
    })?;
    if !canonical_source.starts_with(&canonical_repo) {
        return Err(format!(
            "artifact `{}` resolves outside repository root `{}`",
            source.display(),
            plan.repo_root.display()
        ));
    }
    if is_database_path(source) {
        return Err(format!(
            "artifact `{}` targets a database/WAL/SHM path",
            source.display()
        ));
    }
    let destination = root.join("staged").join(&plan.artifact_rel);
    if meta.file_type().is_symlink() {
        // Copies the canonical target contents; symlink escapes were rejected above.
        let target_meta = std::fs::metadata(&canonical_source)
            .map_err(|error| format!("artifact `{}` is unavailable: {error}", source.display()))?;
        if target_meta.is_dir() {
            copy_tree(&canonical_source, &destination, None, &canonical_source)?;
        } else if target_meta.is_file() {
            copy_file(&canonical_source, &destination, &target_meta)?;
        } else {
            return Err("artifact is not a regular file or directory".to_owned());
        }
    } else if meta.is_dir() {
        copy_tree(source, &destination, None, source)?;
    } else if meta.is_file() {
        copy_file(source, &destination, &meta)?;
    } else {
        return Err(format!(
            "artifact `{}` is not a regular file or directory",
            source.display()
        ));
    }
    Ok(StagingResult {
        root: root.to_path_buf(),
        artifact: destination,
        staged_repo: None,
    })
}

/// Validates a staged artifact (non-empty, no escaping symlinks) and computes
/// its stable sha256 hex digest.
pub(super) fn inspect_staged_artifact(
    artifact: &Path,
    staging_root: &Path,
) -> Result<ArtifactInfo, String> {
    let meta = std::fs::symlink_metadata(artifact).map_err(|error| {
        format!(
            "staged artifact `{}` is missing: {error}",
            artifact.display()
        )
    })?;
    if meta.file_type().is_symlink() {
        return Err("staged artifact must not be a symlink".to_owned());
    }
    if meta.is_file() {
        if meta.len() == 0 {
            return Err("staged artifact is empty (0 bytes)".to_owned());
        }
        let digest = digest_file(artifact)?;
        return Ok(ArtifactInfo {
            kind: ArtifactKind::File,
            digest,
        });
    }
    if !meta.is_dir() {
        return Err("staged artifact is not a regular file or directory".to_owned());
    }
    let canonical_root = std::fs::canonicalize(artifact)
        .map_err(|error| format!("cannot resolve staged artifact: {error}"))?;
    let canonical_staging = std::fs::canonicalize(staging_root)
        .map_err(|error| format!("cannot resolve staging root: {error}"))?;
    if !canonical_root.starts_with(&canonical_staging) {
        return Err("staged artifact escapes the staging root".to_owned());
    }
    let mut entries = Vec::new();
    collect_entries(artifact, &canonical_root, &mut entries)?;
    entries.sort_by(|left, right| left.0.cmp(&right.0));
    let mut hasher = Sha256::new();
    let mut size = 0_u64;
    for (relative, kind) in &entries {
        let path = artifact.join(relative);
        let rel = relative.to_string_lossy().replace('\\', "/");
        match kind {
            EntryKind::Dir => {
                hasher.update(b"dir:");
                hasher.update(rel.as_bytes());
                hasher.update(b"\n");
            }
            EntryKind::File => {
                let meta = std::fs::metadata(&path)
                    .map_err(|error| format!("cannot inspect `{}`: {error}", path.display()))?;
                if meta.len() == 0 {
                    hasher.update(b"file:");
                    hasher.update(rel.as_bytes());
                    hasher.update(b"\n");
                    continue;
                }
                hasher.update(b"file:");
                hasher.update(rel.as_bytes());
                hasher.update(b"\n");
                hash_file_contents(&path, &mut hasher)?;
                size = size.saturating_add(meta.len());
                hasher.update(b"\n");
            }
            EntryKind::Link(target) => {
                hasher.update(b"link:");
                hasher.update(rel.as_bytes());
                hasher.update(b"->");
                hasher.update(target.as_bytes());
                hasher.update(b"\n");
            }
        }
    }
    if size == 0 {
        return Err("staged artifact directory is empty".to_owned());
    }
    Ok(ArtifactInfo {
        kind: ArtifactKind::Dir,
        digest: escape_types::hex::encode(hasher.finalize()),
    })
}

enum EntryKind {
    Dir,
    File,
    Link(String),
}

fn collect_entries(
    root: &Path,
    canonical_root: &Path,
    out: &mut Vec<(PathBuf, EntryKind)>,
) -> Result<(), String> {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let mut children: Vec<PathBuf> = std::fs::read_dir(&dir)
            .map_err(|error| format!("cannot read `{}`: {error}", dir.display()))?
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .collect();
        children.sort();
        for path in children {
            let relative = path
                .strip_prefix(root)
                .map_err(|_| "internal path mismatch".to_owned())?
                .to_path_buf();
            let meta = std::fs::symlink_metadata(&path)
                .map_err(|error| format!("cannot inspect `{}`: {error}", path.display()))?;
            if meta.file_type().is_symlink() {
                let target = std::fs::read_link(&path)
                    .map_err(|error| format!("cannot read link `{}`: {error}", path.display()))?;
                if target.is_absolute() {
                    return Err(format!(
                        "staged artifact symlink `{}` is absolute",
                        relative.display()
                    ));
                }
                let canonical = std::fs::canonicalize(&path).map_err(|_| {
                    format!(
                        "staged artifact symlink `{}` is dangling",
                        relative.display()
                    )
                })?;
                if !canonical.starts_with(canonical_root) {
                    return Err(format!(
                        "staged artifact symlink `{}` escapes the artifact directory",
                        relative.display()
                    ));
                }
                out.push((
                    relative,
                    EntryKind::Link(target.to_string_lossy().into_owned()),
                ));
            } else if meta.is_dir() {
                out.push((relative, EntryKind::Dir));
                stack.push(path);
            } else if meta.is_file() {
                out.push((relative, EntryKind::File));
            }
        }
    }
    Ok(())
}

fn digest_file(path: &Path) -> Result<String, String> {
    let mut hasher = Sha256::new();
    hash_file_contents(path, &mut hasher)?;
    Ok(escape_types::hex::encode(hasher.finalize()))
}

fn hash_file_contents(path: &Path, hasher: &mut Sha256) -> Result<(), String> {
    let mut file =
        File::open(path).map_err(|error| format!("cannot open `{}`: {error}", path.display()))?;
    let mut buffer = [0_u8; 8192];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|error| format!("cannot read `{}`: {error}", path.display()))?;
        if read == 0 {
            return Ok(());
        }
        hasher.update(&buffer[..read]);
    }
}
