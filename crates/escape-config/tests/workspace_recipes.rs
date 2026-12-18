//! Workspace manifest verification recipe loading
//! (`docs/34-mission-runtime.md` §5.3.1, §6.1).

use std::path::PathBuf;

use escape_config::{WorkspaceError, load_workspace_recipes};
use escape_types::{RecipeScope, VerificationRecipe};

fn write_manifest(root: &std::path::Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

fn recipe(id: &str, command: &str) -> VerificationRecipe {
    VerificationRecipe {
        id: id.to_owned(),
        command: command.to_owned(),
        cwd: None,
        scope: RecipeScope::Root,
        timeout_ms: None,
        env: None,
        r#async: true,
        services: None,
    }
}

#[test]
fn jsonc_manifest_parses_recipes_with_defaults_and_scopes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    std::fs::create_dir_all(&root).expect("project dir");
    write_manifest(
        &root,
        r#"{
          // workspace comment
          "version": 1,
          "repos": [
            {
              "id": "escape",
              "root": ".",
              "verification": [
                {
                  "id": "verify-unit",
                  "command": "cargo test -p escape-runtime",
                  "scope": "root",
                  "timeoutMs": 1800000,
                  "async": true,
                },
                {
                  "id": "verify-fmt",
                  "command": "cargo fmt --all --check",
                  "scope": { "paths": ["crates/**"] },
                },
              ],
            },
            {
              "id": "web",
              "root": "../web",
              "verification": [
                { "id": "web-build", "command": "bun run build", "cwd": "../web", },
              ],
            },
          ],
        }"#,
    );

    let loaded = load_workspace_recipes(&root).expect("load recipes");
    assert_eq!(
        loaded.manifest_path,
        Some(root.join(".escape-agent").join("workspace.json"))
    );
    assert_eq!(loaded.root, Some(root.clone()));
    assert_eq!(loaded.repos.len(), 2);
    assert!(loaded.verification.is_empty());

    let escape = loaded.recipes_for_repo_id("escape").expect("escape repo");
    assert_eq!(escape.len(), 2);
    assert_eq!(escape[0].id, "verify-unit");
    assert_eq!(escape[0].command, "cargo test -p escape-runtime");
    assert_eq!(escape[0].scope, RecipeScope::Root);
    assert_eq!(escape[0].timeout_ms, Some(1_800_000));
    assert!(escape[0].r#async);
    assert_eq!(escape[1].id, "verify-fmt");
    assert_eq!(
        escape[1].scope,
        RecipeScope::Paths(vec!["crates/**".to_owned()])
    );
    assert_eq!(
        escape[1].timeout_ms_or_default(),
        1_800_000,
        "omitted timeoutMs uses the 30 minute default"
    );
    assert!(escape[1].r#async, "async defaults to true when omitted");
    assert!(escape[1].cwd.is_none());

    let web = loaded
        .repos
        .iter()
        .find(|repo| repo.id == "web")
        .expect("web repo");
    assert_eq!(web.root, temp.path().join("web"));
    assert_eq!(web.verification[0].cwd.as_deref(), Some("../web"));
    assert_eq!(
        loaded.recipes_for_repo_root(&temp.path().join("web")),
        web.verification.as_slice(),
        "recipes resolve by repo root"
    );
    assert_eq!(
        loaded.recipes_for_repo_root(&root),
        escape,
        "repo root `.` resolves to the workspace root"
    );
}

#[test]
fn top_level_verification_applies_to_manifest_root_and_ancestors_are_searched() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    let nested = root.join("src").join("module");
    std::fs::create_dir_all(&nested).expect("nested dir");
    write_manifest(
        &root,
        r#"{
          "verification": [
            {
              "id": "top-verify",
              "command": "cargo test",
              "env": { "RUST_LOG": "info" },
              "services": ["db"],
              "async": false,
            },
          ],
        }"#,
    );

    let loaded = load_workspace_recipes(&nested).expect("load from ancestor");
    assert_eq!(loaded.root, Some(root.clone()));
    assert!(loaded.repos.is_empty());
    let recipes = loaded.recipes_for_repo_root(&root);
    let mut expected = recipe("top-verify", "cargo test");
    expected.env = Some(std::collections::BTreeMap::from([(
        "RUST_LOG".to_owned(),
        "info".to_owned(),
    )]));
    expected.services = Some(vec!["db".to_owned()]);
    expected.r#async = false;
    assert_eq!(recipes, std::slice::from_ref(&expected));
    assert!(loaded.recipes_for_repo_id("missing").is_none());

    // A repository entry without recipes falls back to top-level recipes.
    write_manifest(
        &root,
        r#"{
          "repos": [{ "id": "empty", "root": "." }],
          "verification": [{ "id": "shared", "command": "cargo check" }],
        }"#,
    );
    let loaded = load_workspace_recipes(&root).expect("load with fallback");
    assert_eq!(
        loaded.recipes_for_repo_root(&root),
        std::slice::from_ref(&recipe("shared", "cargo check"))
    );
}

#[test]
fn absent_manifest_returns_empty_defaults() {
    let temp = tempfile::tempdir().expect("temp dir");
    let loaded = load_workspace_recipes(temp.path()).expect("absent manifest is valid");
    assert_eq!(loaded, escape_config::WorkspaceRecipes::default());
    assert!(loaded.is_empty());
    assert!(loaded.manifest_path.is_none());
    assert!(loaded.root.is_none());
    assert!(loaded.recipes_for_repo_root(temp.path()).is_empty());
}

#[test]
fn validation_rejects_duplicate_ids_and_empty_commands() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();

    write_manifest(
        root,
        r#"{
          "repos": [
            {
              "id": "escape",
              "root": ".",
              "verification": [
                { "id": "dup", "command": "echo a" },
                { "id": "dup", "command": "echo b" }
              ]
            }
          ]
        }"#,
    );
    let error = load_workspace_recipes(root).expect_err("duplicate recipe id");
    assert!(matches!(error, WorkspaceError::Validation(_)));
    assert!(error.to_string().contains("duplicate recipe id"));

    write_manifest(
        root,
        r#"{
          "verification": [{ "id": "empty-cmd", "command": "   " }]
        }"#,
    );
    let error = load_workspace_recipes(root).expect_err("empty command");
    assert!(error.to_string().contains("non-empty command"));

    write_manifest(
        root,
        r#"{
          "repos": [
            { "id": "same", "root": "a", "verification": [] },
            { "id": "same", "root": "b", "verification": [] }
          ]
        }"#,
    );
    let error = load_workspace_recipes(root).expect_err("duplicate repo id");
    assert!(error.to_string().contains("duplicate repository id"));

    write_manifest(root, r#"{ "repos": [{ "id": "", "root": "." }] }"#);
    let error = load_workspace_recipes(root).expect_err("empty repo id");
    assert!(error.to_string().contains("non-empty id"));

    write_manifest(
        root,
        r#"{ "verification": [{ "id": "", "command": "echo" }] }"#,
    );
    let error = load_workspace_recipes(root).expect_err("empty recipe id");
    assert!(error.to_string().contains("non-empty id"));

    write_manifest(root, r#"{ "version": 2, "verification": [] }"#);
    let error = load_workspace_recipes(root).expect_err("unsupported version");
    assert!(
        error
            .to_string()
            .contains("unsupported workspace manifest version")
    );

    write_manifest(root, r#"{ "verification": [ { "id": "broken", "#);
    let error = load_workspace_recipes(root).expect_err("malformed jsonc");
    assert!(matches!(error, WorkspaceError::Validation(_)));
}

#[test]
fn absolute_repo_roots_are_preserved() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    let elsewhere = temp.path().join("elsewhere");
    std::fs::create_dir_all(&root).expect("root");
    write_manifest(
        &root,
        &format!(
            r#"{{
              "repos": [
                {{
                  "id": "abs",
                  "root": {:?},
                  "verification": [{{ "id": "v", "command": "echo ok" }}]
                }}
              ]
            }}"#,
            elsewhere.to_string_lossy()
        ),
    );
    let loaded = load_workspace_recipes(&root).expect("load absolute root");
    assert_eq!(loaded.repos[0].root, normalize(&elsewhere));
    assert_eq!(
        loaded.recipes_for_repo_root(&elsewhere),
        std::slice::from_ref(&recipe("v", "echo ok"))
    );
}

fn normalize(path: &std::path::Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}
