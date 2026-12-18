use serde_json::{Map, Value};

use escape_types::VerifyScope;

/// Explicit verification metadata attached to a tool result or job
/// (`metadata.verification`, `job.metadata.verification`, or a nested
/// `metadata.metadata.verification`). Any present object or `true` acts as an
/// authoritative classification override and may carry the ledger scope.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VerificationOverride {
    pub repo_root: Option<String>,
    pub snapshot_hash: Option<String>,
    pub scope: Option<VerifyScope>,
    pub paths: Option<Vec<String>>,
    pub recipe_id: Option<String>,
}

/// Resolves an explicit verification override from tool/job result metadata.
#[must_use]
pub fn verification_override(
    metadata: Option<&Map<String, Value>>,
) -> Option<VerificationOverride> {
    let map = metadata?;
    if let Some(found) = override_in_map(map) {
        return Some(found);
    }
    for key in ["job", "ticket"] {
        if let Some(job) = map.get(key) {
            if let Some(found) = override_in_value(job) {
                return Some(found);
            }
            if let Some(nested) = job.get("metadata").and_then(Value::as_object)
                && let Some(found) = override_in_map(nested)
            {
                return Some(found);
            }
        }
    }
    map.get("metadata")
        .and_then(Value::as_object)
        .and_then(override_in_map)
}

fn override_in_value(value: &Value) -> Option<VerificationOverride> {
    let map = value.as_object()?;
    override_in_map(map)
}

fn override_in_map(map: &Map<String, Value>) -> Option<VerificationOverride> {
    match map.get("verification")? {
        Value::Bool(true) => Some(VerificationOverride::default()),
        Value::Object(object) => {
            if object.get("verification").and_then(Value::as_bool) == Some(false) {
                return None;
            }
            Some(parse_object(object))
        }
        _ => None,
    }
}

fn parse_object(object: &Map<String, Value>) -> VerificationOverride {
    let string = |camel: &str, snake: &str| {
        object
            .get(camel)
            .or_else(|| object.get(snake))
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .map(str::to_owned)
    };
    let paths = object.get("paths").and_then(Value::as_array).map(|items| {
        items
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect::<Vec<_>>()
    });
    let scope = object
        .get("scope")
        .and_then(Value::as_str)
        .and_then(parse_scope);
    VerificationOverride {
        repo_root: string("repoRoot", "repo_root"),
        snapshot_hash: string("snapshotHash", "snapshot_hash"),
        scope,
        paths: paths.filter(|items| !items.is_empty()),
        recipe_id: string("recipeID", "recipe_id"),
    }
}

fn parse_scope(raw: &str) -> Option<VerifyScope> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "root" => Some(VerifyScope::Root),
        "subtree" => Some(VerifyScope::Subtree),
        "paths" => Some(VerifyScope::Paths),
        _ => None,
    }
}
