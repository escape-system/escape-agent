//! Verification recipe wire types (`docs/34-mission-runtime.md` §5.3, §8.4).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

/// Default verification recipe timeout in milliseconds (30 minutes).
pub const DEFAULT_RECIPE_TIMEOUT_MS: u64 = 1_800_000;

fn default_true() -> bool {
    true
}

/// Coverage scope of a verification recipe.
///
/// Serializes as `"root"`, `"subtree"` or `{"paths": ["..."]}`.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RecipeScope {
    /// The whole repository (default).
    #[default]
    Root,
    /// A path subtree.
    Subtree,
    /// Explicit path globs.
    Paths(Vec<String>),
}

/// Declarative verification recipe loaded from the workspace manifest.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationRecipe {
    /// Unique recipe id per repository.
    pub id: String,
    /// Shell command executed for verification.
    pub command: String,
    /// Working directory relative to the repository root, when not the root.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    /// Coverage scope; defaults to `"root"` when omitted.
    #[serde(default)]
    pub scope: RecipeScope,
    /// Timeout in milliseconds; `None` uses [`DEFAULT_RECIPE_TIMEOUT_MS`].
    #[serde(rename = "timeoutMs", skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Extra environment variables for the verification command.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub env: Option<BTreeMap<String, String>>,
    /// Whether the recipe runs asynchronously; defaults to `true`.
    #[serde(rename = "async", default = "default_true")]
    pub r#async: bool,
    /// Required service ids, when the recipe depends on workspace services.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub services: Option<Vec<String>>,
}

impl VerificationRecipe {
    /// Timeout in milliseconds, falling back to the 30-minute default.
    #[must_use]
    pub fn timeout_ms_or_default(&self) -> u64 {
        self.timeout_ms.unwrap_or(DEFAULT_RECIPE_TIMEOUT_MS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recipe_scope_serializes_root_subtree_and_paths() {
        assert_eq!(RecipeScope::default(), RecipeScope::Root);
        assert_eq!(
            serde_json::to_value(RecipeScope::Root).unwrap(),
            serde_json::json!("root")
        );
        assert_eq!(
            serde_json::to_value(RecipeScope::Subtree).unwrap(),
            serde_json::json!("subtree")
        );
        let paths = RecipeScope::Paths(vec!["crates/**".to_owned(), "src".to_owned()]);
        let json = serde_json::to_value(&paths).unwrap();
        assert_eq!(json, serde_json::json!({"paths": ["crates/**", "src"]}));
        assert_eq!(serde_json::from_value::<RecipeScope>(json).unwrap(), paths);
        assert_eq!(
            serde_json::from_value::<RecipeScope>(serde_json::json!("subtree")).unwrap(),
            RecipeScope::Subtree
        );
    }

    #[test]
    fn recipe_matches_the_wire_shape_and_defaults() {
        let recipe = VerificationRecipe {
            id: "verify-unit".to_owned(),
            command: "cargo test -p escape-runtime".to_owned(),
            cwd: Some("crates/escape-runtime".to_owned()),
            scope: RecipeScope::Paths(vec!["crates/**".to_owned()]),
            timeout_ms: None,
            env: Some(BTreeMap::from([("RUST_LOG".to_owned(), "info".to_owned())])),
            r#async: true,
            services: None,
        };
        let json = serde_json::to_value(&recipe).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "id": "verify-unit",
                "command": "cargo test -p escape-runtime",
                "cwd": "crates/escape-runtime",
                "scope": {"paths": ["crates/**"]},
                "env": {"RUST_LOG": "info"},
                "async": true
            })
        );
        assert!(!json.to_string().contains("null"));
        let round_trip: VerificationRecipe = serde_json::from_value(json).unwrap();
        assert_eq!(round_trip, recipe);
        assert_eq!(recipe.timeout_ms_or_default(), 1_800_000);

        let minimal: VerificationRecipe = serde_json::from_value(serde_json::json!({
            "id": "verify-all",
            "command": "cargo test --workspace"
        }))
        .unwrap();
        assert_eq!(minimal.scope, RecipeScope::Root);
        assert!(minimal.r#async, "async defaults to true when omitted");
        assert_eq!(minimal.timeout_ms_or_default(), DEFAULT_RECIPE_TIMEOUT_MS);
        assert!(minimal.cwd.is_none());
        assert!(minimal.env.is_none());
        assert!(minimal.services.is_none());

        let explicit = VerificationRecipe {
            timeout_ms: Some(5_000),
            r#async: false,
            services: Some(vec!["db".to_owned()]),
            ..minimal
        };
        assert_eq!(explicit.timeout_ms_or_default(), 5_000);
        let explicit_json = serde_json::to_value(&explicit).unwrap();
        assert_eq!(explicit_json["async"], false);
        assert_eq!(explicit_json["timeoutMs"], 5_000);
        assert_eq!(explicit_json["services"], serde_json::json!(["db"]));
    }
}
