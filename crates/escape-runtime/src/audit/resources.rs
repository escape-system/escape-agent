//! Workspace manifest budgets and safe resource sampling for the audit.

use std::path::PathBuf;

use escape_config::WorkspaceManifest;
use escape_types::audit::ResourceAudit;

use super::ResourceProbe;

/// Loads the workspace manifest discovered from the session directory.
///
/// Invalid manifests are logged and treated as absent (default budgets; no
/// target directory) so the audit endpoint still answers on demand.
pub(super) fn load_manifest(session_directory: &str, session_id: &str) -> WorkspaceManifest {
    match escape_config::load_workspace_manifest(session_directory) {
        Ok(manifest) => manifest,
        Err(error) => {
            tracing::warn!(
                session = %session_id,
                directory = %session_directory,
                %error,
                "workspace manifest is invalid; audit uses default budgets"
            );
            WorkspaceManifest {
                root: PathBuf::from(session_directory),
                ..Default::default()
            }
        }
    }
}

fn probe_path(manifest: &WorkspaceManifest, session_directory: &str) -> PathBuf {
    if let Some(target) = manifest
        .budgets
        .target_dir
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let resolved = manifest.resolve_workspace_path(target);
        if resolved.exists() {
            return resolved;
        }
    }
    if !manifest.root.as_os_str().is_empty() && manifest.root.exists() {
        manifest.root.clone()
    } else {
        PathBuf::from(session_directory)
    }
}

/// Samples OS resources and reports configured active target directories.
pub(super) fn sample(
    probe: &dyn ResourceProbe,
    session_directory: &str,
    manifest: &WorkspaceManifest,
) -> ResourceAudit {
    let path = probe_path(manifest, session_directory);
    let availability = probe.probe(&path);
    let target_dirs = escape_jobs::active_target_dirs(&manifest.budgets);
    ResourceAudit {
        disk_free_bytes: availability.disk_free_bytes,
        ram_available_bytes: availability.ram_available_bytes,
        active_target_dirs: (!target_dirs.is_empty()).then_some(target_dirs),
    }
}
