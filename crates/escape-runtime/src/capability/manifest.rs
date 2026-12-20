//! Workspace manifest policy extracted into the effective capability profile
//! (`docs/34-mission-runtime.md` §6.1, §6.2.3).

use escape_config::WorkspaceManifest;

/// Live SQLite database/sidecar patterns protected whenever a manifest exists.
pub const DEFAULT_LIVE_DB_PATTERNS: [&str; 3] = ["*.db", "*.db-wal", "*.db-shm"];

/// Manifest-derived live/protected path and deploy-service policy.
///
/// Mission-profile `protectedPaths` live separately on
/// [`super::types::EffectiveCapabilityProfile::protected_paths`] and keep their
/// existing `capability_not_in_profile` denial; every pattern here denies
/// ordinary side-effecting tools with `live_path_protected`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct WorkspaceManifestPolicy {
    /// Absolute workspace root the manifest globs are relative to.
    pub root: Option<String>,
    /// Manifest `livePaths` plus service `livePath` globs.
    pub live_paths: Vec<String>,
    /// Manifest top-level and repository `protectedPaths` globs.
    pub protected_paths: Vec<String>,
    /// Default `*.db` / `*.db-wal` / `*.db-shm` patterns.
    pub db_patterns: Vec<String>,
    /// Configured manifest service ids (deploy gate).
    pub services: Vec<String>,
    /// Populated when `.escape-agent/workspace.json` exists but fails to parse
    /// or validate, causing mutating/exec/deploy actions to fail closed.
    pub invalid_reason: Option<String>,
}

impl WorkspaceManifestPolicy {
    /// Builds the policy from a strictly loaded workspace manifest. Absent
    /// manifests produce an empty policy (no restrictions).
    #[must_use]
    pub fn from_manifest(manifest: &WorkspaceManifest) -> Self {
        if !manifest.present() {
            return Self::default();
        }
        let mut live_paths = Vec::new();
        for pattern in &manifest.live_paths {
            push_pattern(&mut live_paths, pattern);
        }
        let mut services = Vec::new();
        for service in &manifest.services {
            let id = service.id.trim();
            if !id.is_empty() {
                services.push(id.to_owned());
            }
            let live = service.live_path.trim().trim_start_matches("./");
            let live = live.trim_end_matches('/');
            if live.is_empty() {
                continue;
            }
            push_pattern(&mut live_paths, live);
            if !live.ends_with("/**") {
                push_pattern(&mut live_paths, &format!("{live}/**"));
            }
        }
        let mut protected_paths = Vec::new();
        for pattern in &manifest.protected_paths {
            push_pattern(&mut protected_paths, pattern);
        }
        for repo in &manifest.repos {
            let relative_root = repo
                .root
                .strip_prefix(&manifest.root)
                .ok()
                .map(|path| path.to_string_lossy().replace('\\', "/"))
                .unwrap_or_default();
            let relative_root = relative_root.trim_matches('/');
            for pattern in &repo.protected_paths {
                let pattern = pattern.trim();
                if pattern.is_empty() {
                    continue;
                }
                if relative_root.is_empty() || std::path::Path::new(pattern).is_absolute() {
                    push_pattern(&mut protected_paths, pattern);
                } else {
                    push_pattern(&mut protected_paths, &format!("{relative_root}/{pattern}"));
                }
            }
        }
        let db_patterns = DEFAULT_LIVE_DB_PATTERNS
            .into_iter()
            .map(str::to_owned)
            .collect();
        Self {
            root: Some(manifest.root.to_string_lossy().into_owned()),
            live_paths,
            protected_paths,
            db_patterns,
            services,
            invalid_reason: None,
        }
    }

    /// Whether at least one manifest service is configured for deploy.
    #[must_use]
    pub fn has_service(&self) -> bool {
        !self.services.is_empty()
    }

    /// Whether any live/protected path restriction applies.
    #[must_use]
    pub fn has_path_restrictions(&self) -> bool {
        !self.live_paths.is_empty()
            || !self.protected_paths.is_empty()
            || !self.db_patterns.is_empty()
    }

    /// True when `raw` (relative to tool `directory` or absolute) matches a
    /// live path, protected path or DB sidecar pattern under the manifest root.
    #[must_use]
    pub fn matches_protected_path(&self, directory: &str, raw: &str) -> bool {
        let Some(root) = self.root.as_deref() else {
            return false;
        };
        if !self.has_path_restrictions() {
            return false;
        }
        let normalized = escape_tools::capability::normalize_path(directory, raw);
        let canonical = escape_tools::capability::canonical_path(directory, raw);
        let matches = |pattern: &str| {
            escape_tools::capability::path_matches_glob(root, &normalized, pattern)
                || escape_tools::capability::path_matches_glob(root, &canonical, pattern)
        };
        self.live_paths
            .iter()
            .chain(self.protected_paths.iter())
            .chain(self.db_patterns.iter())
            .any(|pattern| matches(pattern))
    }
}

fn push_pattern(list: &mut Vec<String>, pattern: &str) {
    let pattern = pattern.trim();
    if !pattern.is_empty() && !list.iter().any(|existing| existing == pattern) {
        list.push(pattern.to_owned());
    }
}
