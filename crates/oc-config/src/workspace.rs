//! Workspace manifest verification recipes
//! (`docs/34-mission-runtime.md` §5.3.1, §6.1).
//!
//! Loads `.escape-agent/workspace.json` (JSONC) discovered from a project or
//! repository root and converts its `repos[].verification` and top-level
//! `verification` arrays into [`VerificationRecipe`] values. Repo roots are
//! resolved relative to the workspace root that owns `.escape-agent/` (or kept
//! absolute). An absent manifest yields an empty default; malformed documents,
//! duplicate ids, and empty recipe commands are validation errors.

use std::collections::HashSet;
use std::path::{Component, Path, PathBuf};

use oc_types::VerificationRecipe;
use serde::Deserialize;

use crate::parse_jsonc;

/// Error returned by [`load_workspace_recipes`].
#[derive(Debug, thiserror::Error)]
pub enum WorkspaceError {
    /// The manifest exists but could not be read.
    #[error("failed to read workspace manifest: {0}")]
    Io(#[from] std::io::Error),
    /// The manifest is not valid JSONC or violates the recipe schema.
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
    /// Returns the recipes applicable to `repo_root`.
    ///
    /// A repository entry matching `repo_root` wins when it declares recipes;
    /// otherwise top-level `verification` recipes apply when present.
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

    /// Returns the recipes for a configured repository id.
    #[must_use]
    pub fn recipes_for_repo_id(&self, id: &str) -> Option<&[VerificationRecipe]> {
        self.repos
            .iter()
            .find(|repo| repo.id == id)
            .map(|repo| repo.verification.as_slice())
    }

    /// Returns `true` when the manifest is absent or declares no recipes/repos.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.repos.is_empty() && self.verification.is_empty()
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifest {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default)]
    repos: Vec<RawRepo>,
    #[serde(default)]
    verification: Vec<VerificationRecipe>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRepo {
    #[serde(default)]
    id: String,
    #[serde(default = "default_root")]
    root: String,
    #[serde(default)]
    verification: Vec<VerificationRecipe>,
}

fn default_root() -> String {
    ".".to_owned()
}

/// Discovers and loads `.escape-agent/workspace.json` from `start` or its
/// nearest ancestor and returns its verification recipes.
///
/// When no manifest exists the returned value is an empty default. Validation
/// rejects an unsupported `version` (when present, must be `1`), duplicate repo
/// or recipe ids, and recipes with empty ids/commands.
pub fn load_workspace_recipes(start: impl AsRef<Path>) -> Result<WorkspaceRecipes, WorkspaceError> {
    let start = normalize_path(start.as_ref());
    let Some((workspace_root, manifest_path)) = find_manifest(&start) else {
        return Ok(WorkspaceRecipes::default());
    };
    let text = std::fs::read_to_string(&manifest_path)?;
    let value = parse_jsonc(&text).map_err(|message| {
        WorkspaceError::Validation(format!("{}: {message}", manifest_path.display()))
    })?;
    let raw: RawManifest = serde_json::from_value(value).map_err(|error| {
        WorkspaceError::Validation(format!("{}: {error}", manifest_path.display()))
    })?;
    if let Some(version) = raw.version
        && version != 1
    {
        return Err(WorkspaceError::Validation(format!(
            "unsupported workspace manifest version {version}; expected 1"
        )));
    }
    let top_level = validate_recipes(raw.verification, "top-level verification")?;
    let mut repos = Vec::with_capacity(raw.repos.len());
    let mut seen_repo_ids = HashSet::new();
    for raw_repo in raw.repos {
        let id = raw_repo.id.trim();
        if id.is_empty() {
            return Err(WorkspaceError::Validation(
                "repository entry requires a non-empty id".to_owned(),
            ));
        }
        if !seen_repo_ids.insert(id.to_owned()) {
            return Err(WorkspaceError::Validation(format!(
                "duplicate repository id `{id}`"
            )));
        }
        let raw_root = raw_repo.root.trim();
        if raw_root.is_empty() {
            return Err(WorkspaceError::Validation(format!(
                "repository `{id}` has an empty root"
            )));
        }
        let root = resolve_root(&workspace_root, raw_root);
        let verification = validate_recipes(
            raw_repo.verification,
            &format!("repository `{id}` verification"),
        )?;
        repos.push(WorkspaceRepoRecipes {
            id: id.to_owned(),
            root,
            verification,
        });
    }
    Ok(WorkspaceRecipes {
        manifest_path: Some(manifest_path),
        root: Some(workspace_root),
        repos,
        verification: top_level,
    })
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

fn resolve_root(workspace_root: &Path, raw: &str) -> PathBuf {
    let path = Path::new(raw);
    if path.is_absolute() {
        normalize_path(path)
    } else {
        normalize_path(&workspace_root.join(path))
    }
}

fn validate_recipes(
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

fn normalize_path(path: &Path) -> PathBuf {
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
