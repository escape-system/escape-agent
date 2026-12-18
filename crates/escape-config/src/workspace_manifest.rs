//! Public workspace manifest types and manifest builder
//! (`docs/34-mission-runtime.md` §6.1).

use std::collections::HashSet;
use std::path::{Path, PathBuf};

use escape_types::VerificationRecipe;
use serde::{Deserialize, Serialize};

use crate::workspace::{
    WorkspaceError, check_recipe_services, ensure_within_root, normalize_path, resolve_root,
    validate_globs, validate_health, validate_hook, validate_recipes,
};

/// Default health gate timeout in milliseconds.
pub const DEFAULT_HEALTH_TIMEOUT_MS: u64 = 5_000;
/// Default health gate retry count.
pub const DEFAULT_HEALTH_RETRIES: u32 = 5;

/// Service health gate definition.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceHealth {
    /// Health-check shell command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// Health-check URL.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// Timeout in milliseconds (default 5000).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Retry count (default 5).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub retries: Option<u32>,
}

impl ServiceHealth {
    /// Timeout in milliseconds, falling back to 5000.
    pub fn timeout_ms_or_default(&self) -> u64 {
        self.timeout_ms.unwrap_or(DEFAULT_HEALTH_TIMEOUT_MS)
    }

    /// Retry count, falling back to 5.
    pub fn retries_or_default(&self) -> u32 {
        self.retries.unwrap_or(DEFAULT_HEALTH_RETRIES)
    }
}

/// Service restart/stop/start hooks.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ServiceHooks {
    /// Stop command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    /// Start command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

/// Service definition for deploy and health gates.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceService {
    /// Unique service id.
    pub id: String,
    /// Owning repository id (`repos[].id`).
    #[serde(rename = "repoID")]
    pub repo_id: String,
    /// Live path protected from ordinary tools.
    pub live_path: String,
    /// Built artifact path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artifact_path: Option<String>,
    /// Optional health gate.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub health: Option<ServiceHealth>,
    /// Structured `{stop, start}` hooks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restart: Option<ServiceHooks>,
    /// Top-level stop hook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stop: Option<String>,
    /// Top-level start hook.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub start: Option<String>,
}

impl WorkspaceService {
    /// Canonical hooks: `restart.stop/start` wins field-wise over `stop/start`.
    pub fn effective_hooks(&self) -> ServiceHooks {
        let restart = self.restart.as_ref();
        ServiceHooks {
            stop: restart
                .and_then(|hooks| hooks.stop.clone())
                .or_else(|| self.stop.clone()),
            start: restart
                .and_then(|hooks| hooks.start.clone())
                .or_else(|| self.start.clone()),
        }
    }
}

/// Repository entry with a resolved absolute root.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceRepo {
    /// Unique repository id.
    pub id: String,
    /// Absolute normalized repository root.
    #[serde(default = "default_root_path")]
    pub root: PathBuf,
    /// Languages present in the repository.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub languages: Vec<String>,
    /// Verification recipes for this repository.
    pub verification: Vec<VerificationRecipe>,
    /// Globs protected from ordinary tool writes.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub protected_paths: Vec<String>,
    /// Service ids owned by this repository.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
}

impl Default for WorkspaceRepo {
    fn default() -> Self {
        Self {
            id: String::new(),
            root: default_root_path(),
            languages: Vec::new(),
            verification: Vec::new(),
            protected_paths: Vec::new(),
            services: Vec::new(),
        }
    }
}

/// Preflight and concurrency budgets.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct WorkspaceBudgets {
    /// Minimum free disk in GiB before heavy/deploy jobs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub disk_min_free_gb: Option<u64>,
    /// Minimum available RAM in MiB before heavy/deploy jobs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ram_min_free_mb: Option<u64>,
    /// Maximum concurrent heavy jobs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parallel_heavy_jobs: Option<u64>,
    /// Maximum concurrent cargo target-dir jobs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_parallel_cargo_targets: Option<u64>,
    /// Target directory reported by audit / guarded by concurrency.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub target_dir: Option<String>,
}

/// Full workspace manifest. Serializes as the `GET /api/workspace` summary
/// envelope (`present`, optional `manifestPath`, resolved `root`, ...).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkspaceManifest {
    /// Absolute manifest file path, when discovered.
    pub manifest_path: Option<PathBuf>,
    /// Absolute workspace root (parent of `.escape-agent` when present).
    pub root: PathBuf,
    /// Effective schema version (always `1`).
    pub version: u32,
    /// Repository entries with resolved roots.
    pub repos: Vec<WorkspaceRepo>,
    /// Top-level verification recipes (P1 compatibility).
    pub verification: Vec<VerificationRecipe>,
    /// Top-level protected globs.
    pub protected_paths: Vec<String>,
    /// Live paths only a deploy job may modify.
    pub live_paths: Vec<String>,
    /// Service definitions.
    pub services: Vec<WorkspaceService>,
    /// Preflight/concurrency budgets.
    pub budgets: WorkspaceBudgets,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestSummary<'a> {
    present: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    manifest_path: Option<&'a Path>,
    root: &'a Path,
    version: u32,
    repos: &'a [WorkspaceRepo],
    #[serde(skip_serializing_if = "Option::is_none")]
    verification: Option<&'a [VerificationRecipe]>,
    protected_paths: &'a [String],
    live_paths: &'a [String],
    services: &'a [WorkspaceService],
    budgets: &'a WorkspaceBudgets,
}

impl Serialize for WorkspaceManifest {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        ManifestSummary {
            present: self.present(),
            manifest_path: self.manifest_path.as_deref(),
            root: &self.root,
            version: self.version,
            repos: &self.repos,
            verification: (!self.verification.is_empty()).then_some(self.verification.as_slice()),
            protected_paths: &self.protected_paths,
            live_paths: &self.live_paths,
            services: &self.services,
            budgets: &self.budgets,
        }
        .serialize(serializer)
    }
}

impl Default for WorkspaceManifest {
    fn default() -> Self {
        Self {
            manifest_path: None,
            root: PathBuf::new(),
            version: 1,
            repos: Vec::new(),
            verification: Vec::new(),
            protected_paths: Vec::new(),
            live_paths: Vec::new(),
            services: Vec::new(),
            budgets: WorkspaceBudgets::default(),
        }
    }
}

impl WorkspaceManifest {
    /// Whether `.escape-agent/workspace.json` was discovered.
    pub fn present(&self) -> bool {
        self.manifest_path.is_some()
    }

    /// Workspace root (parent of `.escape-agent`; normalized start when absent).
    pub fn manifest_root(&self) -> &Path {
        &self.root
    }

    /// Resolve a manifest-declared path relative to the workspace root.
    pub fn resolve_workspace_path(&self, raw: impl AsRef<Path>) -> PathBuf {
        normalize_path(&self.root.join(raw))
    }

    /// Repository entry by id.
    pub fn repo(&self, id: &str) -> Option<&WorkspaceRepo> {
        self.repos.iter().find(|repo| repo.id == id)
    }

    /// Service entry by id.
    pub fn service(&self, id: &str) -> Option<&WorkspaceService> {
        self.services.iter().find(|service| service.id == id)
    }

    /// Resolved root for repository `id`.
    pub fn resolve_repo_root(&self, repo_id: &str) -> Option<PathBuf> {
        self.repo(repo_id).map(|repo| repo.root.clone())
    }

    /// Repository containing `path` (longest resolved root prefix wins).
    pub fn repo_for_path(&self, path: &Path) -> Option<&WorkspaceRepo> {
        let path = normalize_path(path);
        self.repos
            .iter()
            .filter(|repo| path.starts_with(&repo.root))
            .max_by_key(|repo| repo.root.components().count())
    }

    /// Canonical hooks for service `service_id`.
    pub fn effective_service_hooks(&self, service_id: &str) -> Option<ServiceHooks> {
        self.service(service_id)
            .map(WorkspaceService::effective_hooks)
    }

    /// Recipes for repository `repo_id`: repo recipes when non-empty, else top-level.
    pub fn effective_recipes_for_repo(&self, repo_id: &str) -> &[VerificationRecipe] {
        match self.repo(repo_id) {
            Some(repo) if !repo.verification.is_empty() => &repo.verification,
            _ => &self.verification,
        }
    }

    /// Resolved service live path.
    pub fn resolve_service_live_path(&self, service: &WorkspaceService) -> PathBuf {
        self.resolve_workspace_path(&service.live_path)
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RawManifest {
    #[serde(default)]
    pub(crate) version: Option<u32>,
    #[serde(default)]
    pub(crate) repos: Vec<WorkspaceRepo>,
    #[serde(default)]
    pub(crate) verification: Vec<VerificationRecipe>,
    #[serde(default)]
    pub(crate) protected_paths: Vec<String>,
    #[serde(default)]
    pub(crate) live_paths: Vec<String>,
    #[serde(default)]
    pub(crate) services: Vec<WorkspaceService>,
    #[serde(default)]
    pub(crate) budgets: WorkspaceBudgets,
}

fn default_root_path() -> PathBuf {
    PathBuf::from(".")
}

pub(crate) fn build_manifest(
    root: PathBuf,
    manifest_path: PathBuf,
    raw: RawManifest,
    strict: bool,
) -> Result<WorkspaceManifest, WorkspaceError> {
    let repos = build_repos(&root, raw.repos, strict)?;
    let verification = validate_recipes(raw.verification, "top-level verification")?;
    let protected_paths = if strict {
        validate_globs(raw.protected_paths, "protectedPaths")?
    } else {
        raw.protected_paths
    };
    let live_paths = if strict {
        validate_globs(raw.live_paths, "livePaths")?
    } else {
        raw.live_paths
    };
    let repo_ids: HashSet<String> = repos.iter().map(|repo| repo.id.clone()).collect();
    let (services, service_ids) = build_services(&root, raw.services, &repo_ids, strict)?;
    if strict {
        for repo in &repos {
            for service_id in &repo.services {
                if !service_ids.contains(service_id.as_str()) {
                    return Err(WorkspaceError::Validation(format!(
                        "repository `{}` references unknown service `{service_id}`",
                        repo.id
                    )));
                }
            }
            for recipe in &repo.verification {
                check_recipe_services(recipe, &service_ids, &format!("repository `{}`", repo.id))?;
            }
        }
        for recipe in &verification {
            check_recipe_services(recipe, &service_ids, "top-level")?;
        }
        if let Some(target_dir) = &raw.budgets.target_dir {
            ensure_within_root(&root, target_dir, "budgets.targetDir")?;
        }
    }
    Ok(WorkspaceManifest {
        manifest_path: Some(manifest_path),
        root,
        version: 1,
        repos,
        verification,
        protected_paths,
        live_paths,
        services,
        budgets: raw.budgets,
    })
}

fn build_repos(
    root: &Path,
    raw_repos: Vec<WorkspaceRepo>,
    strict: bool,
) -> Result<Vec<WorkspaceRepo>, WorkspaceError> {
    let mut seen = HashSet::new();
    let mut repos = Vec::with_capacity(raw_repos.len());
    for repo in raw_repos {
        let id = repo.id.trim();
        if id.is_empty() {
            return Err(WorkspaceError::Validation(
                "repository entry requires a non-empty id".to_owned(),
            ));
        }
        if !seen.insert(id.to_owned()) {
            return Err(WorkspaceError::Validation(format!(
                "duplicate repository id `{id}`"
            )));
        }
        let raw_root = repo.root.to_string_lossy();
        let raw_root = raw_root.trim();
        if raw_root.is_empty() {
            return Err(WorkspaceError::Validation(format!(
                "repository `{id}` has an empty root"
            )));
        }
        let root_path = if strict {
            ensure_within_root(root, raw_root, &format!("repository `{id}` root"))?
        } else {
            resolve_root(root, raw_root)
        };
        let verification = validate_recipes(
            repo.verification,
            &format!("repository `{id}` verification"),
        )?;
        let protected_paths = if strict {
            validate_globs(
                repo.protected_paths,
                &format!("repository `{id}` protectedPaths"),
            )?
        } else {
            repo.protected_paths
        };
        repos.push(WorkspaceRepo {
            id: id.to_owned(),
            root: root_path,
            languages: repo.languages,
            verification,
            protected_paths,
            services: repo.services,
        });
    }
    Ok(repos)
}

fn build_services(
    root: &Path,
    raw_services: Vec<WorkspaceService>,
    repo_ids: &HashSet<String>,
    strict: bool,
) -> Result<(Vec<WorkspaceService>, HashSet<String>), WorkspaceError> {
    let mut seen = HashSet::new();
    let mut services = Vec::with_capacity(raw_services.len());
    for mut service in raw_services {
        if strict {
            let id = service.id.trim().to_owned();
            if id.is_empty() {
                return Err(WorkspaceError::Validation(
                    "service entry requires a non-empty id".to_owned(),
                ));
            }
            if !seen.insert(id.clone()) {
                return Err(WorkspaceError::Validation(format!(
                    "duplicate service id `{id}`"
                )));
            }
            if service.repo_id.trim().is_empty() {
                return Err(WorkspaceError::Validation(format!(
                    "service `{id}`: repoID must not be empty"
                )));
            }
            let repo_id = service.repo_id.trim().to_owned();
            if !repo_ids.contains(&repo_id) {
                return Err(WorkspaceError::Validation(format!(
                    "service `{id}`: unknown repoID `{repo_id}`"
                )));
            }
            let context = format!("service `{id}`");
            ensure_within_root(root, &service.live_path, &format!("{context} livePath"))?;
            if let Some(artifact_path) = &service.artifact_path {
                ensure_within_root(root, artifact_path, &format!("{context} artifactPath"))?;
            }
            if let Some(health) = &service.health {
                validate_health(health, &context)?;
            }
            if let Some(restart) = &service.restart {
                validate_hook(restart.stop.as_deref(), "restart.stop", &context)?;
                validate_hook(restart.start.as_deref(), "restart.start", &context)?;
            }
            validate_hook(service.stop.as_deref(), "stop", &context)?;
            validate_hook(service.start.as_deref(), "start", &context)?;
            service.id = id;
            service.repo_id = repo_id;
        }
        services.push(service);
    }
    Ok((services, seen))
}
