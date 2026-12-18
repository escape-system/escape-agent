//! Workspace manifest discovery, validation and verification recipes
//! (`docs/34-mission-runtime.md` §5.3.1, §6.1).
//!
//! [`load_workspace_manifest`] parses and strictly validates the full P2
//! `.escape-agent/workspace.json`; [`load_workspace_recipes`] preserves the P1
//! recipe-only lenient view. Both use JSONC parsing and ancestor discovery.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use escape_types::VerificationRecipe;

use crate::parse_jsonc;
use crate::workspace_manifest::{RawManifest, ServiceHealth, WorkspaceManifest, build_manifest};

/// Error returned by the workspace manifest loaders.
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    /// The manifest exists but could not be read.
    #[error("failed to read workspace manifest: {0}")]
    Io(#[from] std::io::Error),
    /// The manifest is not valid JSONC or violates the manifest schema.
    #[error("invalid workspace manifest: {0}")]
    Validation(String),
}

/// Verification recipes declared for one repository root.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceRepoRecipes {
    /// Repository id (`repos[].id`).
    pub id: String,
    /// Absolute normalized repository root.
    pub root: PathBuf,
    /// Recipes declared under `repos[].verification`.
    pub verification: Vec<VerificationRecipe>,
}

/// Loaded workspace recipe view for one manifest.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceRecipes {
    /// Absolute path of the manifest file, when present.
    pub manifest_path: Option<PathBuf>,
    /// Absolute workspace root (the directory containing `.escape-agent`).
    pub root: Option<PathBuf>,
    /// Per-repository recipe lists.
    pub repos: Vec<WorkspaceRepoRecipes>,
    /// Top-level `verification` recipes applied to the workspace root.
    pub verification: Vec<VerificationRecipe>,
}

impl WorkspaceRecipes {
    /// Recipes applicable to `repo_root`; repo recipes win when non-empty.
    #[must_use]
    pub fn recipes_for_repo_root(&self, repo_root: &Path) -> &[VerificationRecipe] {
        let normalized = normalize_path(repo_root);
        if let Some(repo) = self.repos.iter().find(|repo| repo.root == normalized)
            && !repo.verification.is_empty()
        {
            return &repo.verification;
        }
        &self.verification
    }

    /// Recipes for a configured repository id.
    #[must_use]
    pub fn recipes_for_repo_id(&self, id: &str) -> Option<&[VerificationRecipe]> {
        self.repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| repo.verification.as_slice())
    }

    /// `true` when absent or declaring no repos/recipes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.repos.is_empty() && self.verification.is_empty()
    }
}

fn read_raw(start: &Path) -> Result<Option<(PathBuf, PathBuf, RawManifest)>, WorkspaceError> {
    let start = normalize_path(start);
    let Some((workspace_root, manifest_path)) = find_manifest(&start) else {
        return Ok(None);
    };
    let text = std::fs::read_to_string(&manifest_path)?;
    let value = parse_jsonc(&text).map_err(|message| {
        WorkspaceError::Validation(format!("{}: {message}", manifest_path.display()))
    })?;
    let raw: RawManifest = serde_json::from_value(value).map_err(|error| {
        WorkspaceError::Validation(format!("{}: {error}", manifest_path.display()))
    })?;
    Ok(Some((workspace_root, manifest_path, raw)))
}

fn check_version(version: Option<u32>) -> Result<(), WorkspaceError> {
    if let Some(version) = version
        && version != 1
    {
        return Err(WorkspaceError::Validation(format!(
            "unsupported workspace manifest version {version}; expected 1"
        )));
    }
    Ok(())
}

/// Discovers and loads `.escape-agent/workspace.json` verification recipes
/// (P1 compatibility view; lenient about P2-only manifest fields).
pub fn load_workspace_recipes(start: impl AsRef<Path>) -> Result<WorkspaceRecipes, WorkspaceError> {
    let start = normalize_path(start.as_ref());
    let Some((workspace_root, manifest_path, raw)) = read_raw(&start)? else {
        return Ok(WorkspaceRecipes::default());
    };
    check_version(raw.version)?;
    let manifest = build_manifest(workspace_root, manifest_path, raw, false)?;
    Ok(WorkspaceRecipes {
        manifest_path: manifest.manifest_path,
        root: Some(manifest.root),
        repos: manifest
            .repos
            .into_iter()
            .map(|repo| WorkspaceRepoRecipes {
                id: repo.id,
                root: repo.root,
                verification: repo.verification,
            })
            .collect(),
        verification: manifest.verification,
    })
}

/// Discovers and loads the full `.escape-agent/workspace.json` manifest.
///
/// Absent manifests yield an empty default with `root` set to normalized
/// `start`. Strict validation rejects unsupported versions, duplicate ids,
/// dangling references, escaping paths, invalid globs and invalid health/hooks.
pub fn load_workspace_manifest(
    start: impl AsRef<Path>,
) -> Result<WorkspaceManifest, WorkspaceError> {
    let start = normalize_path(start.as_ref());
    let Some((root, manifest_path, raw)) = read_raw(&start)? else {
        let root = if start.is_file() {
            start.parent().map_or(start.clone(), normalize_path)
        } else {
            start
        };
        return Ok(WorkspaceManifest {
            root,
            ..WorkspaceManifest::default()
        });
    };
    check_version(raw.version)?;
    build_manifest(root, manifest_path, raw, true)
}

pub(crate) fn validate_recipes(
    recipes: Vec<VerificationRecipe>,
    context: &str,
) -> Result<Vec<VerificationRecipe>, WorkspaceError> {
    let mut seen = HashSet::new();
    for recipe in &recipes {
        let id = recipe.id.trim();
        if id.is_empty() {
            return Err(WorkspaceError::Validation(format!(
                "{context}: recipe requires a non-empty id"
            )));
        }
        if recipe.command.trim().is_empty() {
            return Err(WorkspaceError::Validation(format!(
                "{context}: recipe `{id}` requires a non-empty command"
            )));
        }
        if !seen.insert(id.to_owned()) {
            return Err(WorkspaceError::Validation(format!(
                "{context}: duplicate recipe id `{id}`"
            )));
        }
    }
    Ok(recipes)
}

pub(crate) fn check_recipe_services(
    recipe: &VerificationRecipe,
    service_ids: &HashSet<String>,
    context: &str,
) -> Result<(), WorkspaceError> {
    if let Some(services) = &recipe.services {
        for service_id in services {
            if !service_ids.contains(service_id.as_str()) {
                return Err(WorkspaceError::Validation(format!(
                    "{context} recipe `{}` references unknown service `{service_id}`",
                    recipe.id
                )));
            }
        }
    }
    Ok(())
}

pub(crate) fn validate_health(health: &ServiceHealth, context: &str) -> Result<(), WorkspaceError> {
    let command = health.command.as_deref();
    let url = health.url.as_deref();
    if command.is_some_and(|value| value.trim().is_empty()) {
        return Err(WorkspaceError::Validation(format!(
            "{context}: health.command must not be empty"
        )));
    }
    if url.is_some_and(|value| value.trim().is_empty()) {
        return Err(WorkspaceError::Validation(format!(
            "{context}: health.url must not be empty"
        )));
    }
    if command.is_none() && url.is_none() {
        return Err(WorkspaceError::Validation(format!(
            "{context}: health requires a non-empty command or url"
        )));
    }
    Ok(())
}

pub(crate) fn validate_hook(
    value: Option<&str>,
    name: &str,
    context: &str,
) -> Result<(), WorkspaceError> {
    if value.is_some_and(|command| command.trim().is_empty()) {
        return Err(WorkspaceError::Validation(format!(
            "{context}: {name} hook must not be empty"
        )));
    }
    Ok(())
}

pub(crate) fn validate_globs(
    globs: Vec<String>,
    context: &str,
) -> Result<Vec<String>, WorkspaceError> {
    for glob in &globs {
        validate_glob(glob, context)?;
    }
    Ok(globs)
}

fn validate_glob(glob: &str, context: &str) -> Result<(), WorkspaceError> {
    if glob.trim().is_empty() {
        return Err(WorkspaceError::Validation(format!(
            "{context}: glob must not be empty"
        )));
    }
    if glob.contains('\0') {
        return Err(WorkspaceError::Validation(format!(
            "{context}: glob `{glob}` contains NUL"
        )));
    }
    if glob.split(['/', '\\']).any(|segment| segment == "..") {
        return Err(WorkspaceError::Validation(format!(
            "{context}: glob `{glob}` must not contain a `..` segment"
        )));
    }
    let mut bracket = false;
    let mut escaped = false;
    for ch in glob.chars() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' => escaped = true,
            '[' if !bracket => bracket = true,
            '[' => {
                return Err(WorkspaceError::Validation(format!(
                    "{context}: glob `{glob}` has a nested `[`"
                )));
            }
            ']' if bracket => bracket = false,
            ']' => {
                return Err(WorkspaceError::Validation(format!(
                    "{context}: glob `{glob}` has an unmatched `]`"
                )));
            }
            _ => {}
        }
    }
    if bracket {
        return Err(WorkspaceError::Validation(format!(
            "{context}: glob `{glob}` has an unclosed `[`"
        )));
    }
    Ok(())
}

pub(crate) fn ensure_within_root(
    root: &Path,
    raw: &str,
    context: &str,
) -> Result<PathBuf, WorkspaceError> {
    let raw = raw.trim();
    if raw.is_empty() {
        return Err(WorkspaceError::Validation(format!(
            "{context}: path must not be empty"
        )));
    }
    let path = Path::new(raw);
    let resolved = if path.is_absolute() {
        normalize_path(path)
    } else {
        normalize_path(&root.join(path))
    };
    if !resolved.starts_with(root) {
        return Err(WorkspaceError::Validation(format!(
            "{context}: path `{raw}` escapes workspace root `{}`",
            root.display()
        )));
    }
    if let Ok(canonical_root) = std::fs::canonicalize(root) {
        let mut probe = resolved.as_path();
        loop {
            if let Ok(canonical) = std::fs::canonicalize(probe) {
                if !canonical.starts_with(&canonical_root) {
                    return Err(WorkspaceError::Validation(format!(
                        "{context}: path `{raw}` resolves outside workspace root `{}`",
                        root.display()
                    )));
                }
                break;
            }
            let Some(parent) = probe.parent() else { break };
            probe = parent;
        }
    }
    Ok(resolved)
}

fn find_manifest(start: &Path) -> Option<(PathBuf, PathBuf)> {
    let mut directory = if start.is_file() {
        start.parent()?.to_path_buf()
    } else {
        start.to_path_buf()
    };
    loop {
        let manifest = directory.join(".escape-agent").join("workspace.json");
        if manifest.is_file() {
            return Some((directory, manifest));
        }
        if !directory.pop() {
            return None;
        }
    }
}

pub(crate) fn resolve_root(workspace_root: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize_path(path)
    } else {
        normalize_path(&workspace_root.join(path))
    }
}

pub(crate) fn normalize_path(path: &Path) -> PathBuf {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                out.pop();
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}
