//! Verification recipe helpers: scope mapping, command env prefixing and the
//! opaque transport metadata attached to async verification jobs
//! (`docs/34-mission-runtime.md` §5.3).

use std::collections::BTreeMap;

use escape_config::{WorkspaceError, load_workspace_recipes};
use escape_types::{RecipeScope, VerificationRecipe, VerifyScope};
use serde_json::{Map, Value, json};

/// Maps a manifest recipe scope to the wire verification scope and optional
/// explicit path globs.
#[must_use]
pub(crate) fn scope_parts(scope: &RecipeScope) -> (VerifyScope, Option<Vec<String>>) {
    match scope {
        RecipeScope::Root => (VerifyScope::Root, None),
        RecipeScope::Subtree => (VerifyScope::Subtree, None),
        RecipeScope::Paths(paths) => {
            let paths = paths
                .iter()
                .filter(|path| !path.trim().is_empty())
                .cloned()
                .collect::<Vec<_>>();
            let paths = (!paths.is_empty()).then_some(paths);
            (VerifyScope::Paths, paths)
        }
    }
}

/// Parses the lowercase `scope` string stored in verification payloads/rows.
#[must_use]
pub(crate) fn scope_from_wire(raw: &str) -> VerifyScope {
    match raw.trim().to_ascii_lowercase().as_str() {
        "subtree" => VerifyScope::Subtree,
        "paths" => VerifyScope::Paths,
        _ => VerifyScope::Root,
    }
}

/// Loads the configured recipes applicable to `repo_root`.
pub(crate) fn recipes_for_repo(
    repo_root: &std::path::Path,
) -> Result<Vec<VerificationRecipe>, WorkspaceError> {
    let loaded = load_workspace_recipes(repo_root)?;
    Ok(loaded.recipes_for_repo_root(repo_root).to_vec())
}

/// Prefixes `command` with `env` assignments when the recipe declares them.
///
/// Values are single-quoted with POSIX escaping so shell metacharacters and
/// spaces survive intact inside the existing shell runner.
#[must_use]
pub(crate) fn command_with_env(command: &str, env: Option<&BTreeMap<String, String>>) -> String {
    let Some(env) = env.filter(|env| !env.is_empty()) else {
        return command.to_owned();
    };
    let assignments = env
        .iter()
        .map(|(key, value)| shell_quote(&format!("{key}={value}")))
        .collect::<Vec<_>>()
        .join(" ");
    format!("env {assignments} {command}")
}

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Builds `{"verification": {...}}` job metadata for an async recipe run.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verification_job_metadata(
    repo_root: &str,
    snapshot_hash: &str,
    scope: VerifyScope,
    paths: Option<&[String]>,
    recipe_id: &str,
    verification_id: &str,
    timeout_ms: u64,
    command: &str,
) -> Value {
    let mut verification = Map::new();
    verification.insert("repoRoot".to_owned(), json!(repo_root));
    verification.insert("snapshotHash".to_owned(), json!(snapshot_hash));
    verification.insert("scope".to_owned(), json!(scope.as_str()));
    if let Some(paths) = paths.filter(|paths| !paths.is_empty()) {
        verification.insert("paths".to_owned(), json!(paths));
    }
    verification.insert("recipeID".to_owned(), json!(recipe_id));
    verification.insert("id".to_owned(), json!(verification_id));
    verification.insert("timeoutMs".to_owned(), json!(timeout_ms));
    verification.insert("command".to_owned(), json!(command));
    verification.insert("managed".to_owned(), json!(true));
    json!({ "verification": Value::Object(verification) })
}

/// Parsed subset of verification job metadata used to rebuild watchers on boot.
#[derive(Debug, Clone, Default)]
pub(crate) struct VerificationJobMeta {
    pub repo_root: Option<String>,
    pub snapshot_hash: Option<String>,
    pub scope: Option<VerifyScope>,
    pub paths: Option<Vec<String>>,
    pub recipe_id: Option<String>,
    pub verification_id: Option<String>,
    pub timeout_ms: Option<u64>,
    pub command: Option<String>,
}

/// Parses `{"verification": {...}}` metadata attached to a job snapshot.
#[must_use]
pub(crate) fn parse_verification_job_metadata(
    metadata: Option<&Value>,
) -> Option<VerificationJobMeta> {
    let object = metadata?.get("verification")?.as_object()?;
    let string = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    let scope = match object.get("scope") {
        Some(Value::String(raw)) => Some(scope_from_wire(raw)),
        Some(Value::Object(_)) => Some(VerifyScope::Paths),
        _ => None,
    };
    let paths = object
        .get("paths")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .filter(|paths| !paths.is_empty());
    Some(VerificationJobMeta {
        repo_root: string("repoRoot"),
        snapshot_hash: string("snapshotHash"),
        scope,
        paths,
        recipe_id: string("recipeID"),
        verification_id: string("id"),
        timeout_ms: object.get("timeoutMs").and_then(Value::as_u64),
        command: string("command"),
    })
}

/// Returns `true` when JSON metadata marks a verification/job outcome as
/// degraded (for example skipped optional verifiers). Never treated as passed.
#[must_use]
pub(crate) fn metadata_is_degraded(metadata: Option<&Value>) -> bool {
    let Some(map) = metadata.and_then(Value::as_object) else {
        return false;
    };
    metadata_map_is_degraded(map)
}

/// Returns `true` when a metadata object (or its nested `verification` object)
/// marks a verification/job outcome as degraded.
#[must_use]
pub(crate) fn metadata_map_is_degraded(map: &Map<String, Value>) -> bool {
    if map.get("degraded").and_then(Value::as_bool) == Some(true)
        || map
            .get("status")
            .and_then(Value::as_str)
            .is_some_and(|status| status.eq_ignore_ascii_case("degraded"))
    {
        return true;
    }
    map.get("verification")
        .and_then(Value::as_object)
        .is_some_and(|verification| {
            verification.get("degraded").and_then(Value::as_bool) == Some(true)
                || verification
                    .get("status")
                    .and_then(Value::as_str)
                    .is_some_and(|status| status.eq_ignore_ascii_case("degraded"))
        })
}

/// Whether tool/result metadata describes a managed async recipe job (its
/// evidence is recorded by the pipeline watcher, not the foreground tool path).
#[must_use]
pub(crate) fn is_managed_verification_metadata(metadata: Option<&Map<String, Value>>) -> bool {
    let Some(metadata) = metadata else {
        return false;
    };
    let direct = metadata
        .get("verification")
        .and_then(Value::as_object)
        .and_then(|object| object.get("managed"))
        .and_then(Value::as_bool);
    if direct == Some(true) {
        return true;
    }
    ["job", "ticket"].iter().any(|key| {
        metadata
            .get(*key)
            .and_then(Value::as_object)
            .and_then(|job| job.get("metadata"))
            .and_then(Value::as_object)
            .and_then(|job_meta| job_meta.get("verification"))
            .and_then(Value::as_object)
            .and_then(|object| object.get("managed"))
            .and_then(Value::as_bool)
            == Some(true)
    })
}
