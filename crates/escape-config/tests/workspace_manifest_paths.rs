//! Workspace manifest path containment, symlink, glob and health validation
//! (`docs/34-mission-runtime.md` §6.1).

#![allow(clippy::too_many_lines)]

use std::path::Path;

use escape_config::{WorkspaceError, load_workspace_manifest, load_workspace_recipes};
use serde_json::{Value, json};

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

fn write_json(root: &Path, value: &Value) {
    write_manifest(root, &serde_json::to_string_pretty(value).expect("json"));
}

fn validation_error(root: &Path, contents: &str, needle: &str) {
    write_manifest(root, contents);
    let error = load_workspace_manifest(root).expect_err("manifest must fail validation");
    assert!(
        matches!(error, WorkspaceError::Validation(_)),
        "expected validation error, got {error:?}"
    );
    let message = error.to_string();
    assert!(
        message.contains(needle),
        "error `{message}` should contain `{needle}`"
    );
}

#[test]
fn repo_paths_live_artifact_and_target_must_stay_inside_workspace_root() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(temp.path().join("outside")).expect("outside");

    validation_error(
        &root,
        r#"{ "repos": [{ "id": "repo", "root": "../outside" }] }"#,
        "escapes workspace root",
    );
    validation_error(
        &root,
        r#"{ "repos": [{ "id": "repo", "root": "a/../../outside" }] }"#,
        "escapes workspace root",
    );

    let outside_abs = temp.path().join("outside");
    write_json(
        &root,
        &json!({
            "repos": [{ "id": "repo", "root": outside_abs.to_string_lossy() }]
        }),
    );
    let error = load_workspace_manifest(&root).expect_err("absolute repo outside rejected");
    assert!(error.to_string().contains("escapes workspace root"));

    validation_error(
        &root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{ "id": "api", "repoID": "repo", "livePath": "../outside" }]
        }"#,
        "service `api` livePath: path `../outside` escapes workspace root",
    );

    validation_error(
        &root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api",
            "repoID": "repo",
            "livePath": "live/api",
            "artifactPath": "/tmp/outside/escape"
          }]
        }"#,
        "service `api` artifactPath: path `/tmp/outside/escape` escapes workspace root",
    );

    validation_error(
        &root,
        r#"{ "budgets": { "targetDir": "../outside/target" } }"#,
        "budgets.targetDir: path `../outside/target` escapes workspace root",
    );
    validation_error(
        &root,
        r#"{ "budgets": { "targetDir": "/tmp/outside/target" } }"#,
        "escapes workspace root",
    );

    validation_error(
        &root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{ "id": "api", "repoID": "repo", "livePath": "   " }]
        }"#,
        "path must not be empty",
    );

    // Paths resolving inside the root (including normalized `a/../b`) pass,
    // and absolute paths inside the workspace root are accepted.
    let inside_target = root.join("target");
    write_json(
        &root,
        &json!({
            "repos": [{
                "id": "repo",
                "root": root.to_string_lossy()
            }],
            "services": [{
                "id": "api",
                "repoID": "repo",
                "livePath": "var/../live/api",
                "artifactPath": "target/release/escape"
            }],
            "budgets": { "targetDir": inside_target.to_string_lossy() }
        }),
    );
    let manifest = load_workspace_manifest(&root).expect("inside paths accepted");
    assert_eq!(manifest.repos[0].root, root);
    assert_eq!(
        manifest.budgets.target_dir,
        Some(inside_target.to_string_lossy().into_owned())
    );
}

#[cfg(unix)]
#[test]
fn symlink_escape_is_rejected_canonically() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&outside).expect("outside");
    std::os::unix::fs::symlink(&outside, root.join("link")).expect("symlink");
    write_manifest(
        &root,
        r#"{
          "repos": [{ "id": "repo", "root": "link" }],
          "services": [{ "id": "api", "repoID": "repo", "livePath": "link/live" }]
        }"#,
    );
    let error = load_workspace_manifest(&root).expect_err("symlink escape rejected");
    assert!(matches!(error, WorkspaceError::Validation(_)));
    assert!(
        error
            .to_string()
            .contains("resolves outside workspace root"),
        "{error}"
    );
}

#[test]
fn invalid_globs_are_rejected() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();
    for (pattern, needle) in [
        ("   ", "glob must not be empty"),
        ("docs/\0secret", "contains NUL"),
        ("docs/../secrets/**", "`..` segment"),
        ("docs/[...", "unclosed `[`"),
        ("docs/...]", "unmatched `]`"),
        ("docs/[[a]]", "nested `[`"),
    ] {
        let manifest = json!({ "protectedPaths": [pattern] });
        write_json(root, &manifest);
        let error = load_workspace_manifest(root).expect_err("invalid glob");
        assert!(matches!(error, WorkspaceError::Validation(_)));
        assert!(
            error.to_string().contains(needle),
            "pattern {pattern:?}: {error}"
        );
    }

    for live in ["live/../db.sqlite", "live/[abc", "live/abc]"] {
        let manifest = json!({ "livePaths": [live] });
        write_json(root, &manifest);
        let error = load_workspace_manifest(root).expect_err("invalid live glob");
        assert!(error.to_string().contains("livePaths"), "{error}");
    }

    write_manifest(
        root,
        r#"{
          "repos": [{
            "id": "repo",
            "root": ".",
            "protectedPaths": ["docs/[a-z]**", "**/*.pem"]
          }],
          "livePaths": ["var/lib/escape/*.sqlite"]
        }"#,
    );
    load_workspace_manifest(root).expect("valid balanced globs");
}

#[test]
fn health_and_hooks_reject_empty_values() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();

    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live", "health": {}
          }]
        }"#,
        "health requires a non-empty command or url",
    );
    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live",
            "health": { "command": "   " }
          }]
        }"#,
        "health.command must not be empty",
    );
    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live",
            "health": { "url": "" }
          }]
        }"#,
        "health.url must not be empty",
    );
    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live",
            "health": { "url": "http://127.0.0.1:1/health", "command": "" }
          }]
        }"#,
        "health.command must not be empty",
    );
    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live",
            "restart": { "stop": " ", "start": "systemctl start api" }
          }]
        }"#,
        "restart.stop hook must not be empty",
    );
    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live", "stop": ""
          }]
        }"#,
        "stop hook must not be empty",
    );
    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live", "start": "  "
          }]
        }"#,
        "start hook must not be empty",
    );

    write_manifest(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api",
            "repoID": "repo",
            "livePath": "live",
            "health": { "url": "http://127.0.0.1:4096/api/info" }
          }]
        }"#,
    );
    let manifest = load_workspace_manifest(root).expect("url-only health accepted");
    let health = manifest.services[0].health.as_ref().expect("health");
    assert_eq!(health.timeout_ms_or_default(), 5_000);
    assert_eq!(health.retries_or_default(), 5);

    write_manifest(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{
            "id": "api", "repoID": "repo", "livePath": "live",
            "restart": { "stop": "stop api", "start": "start api" }
          }]
        }"#,
    );
    load_workspace_manifest(root).expect("non-empty hooks accepted");
}

#[test]
fn malformed_jsonc_is_a_validation_error() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();
    write_manifest(root, r#"{ "version": 1, "repos": [ {"#);
    let error = load_workspace_manifest(root).expect_err("malformed jsonc");
    assert!(matches!(error, WorkspaceError::Validation(_)));
}

#[test]
fn p1_recipe_loader_remains_lenient_for_p1_only_shapes() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path().join("project");
    let web = temp.path().join("web");
    std::fs::create_dir_all(&root).expect("root");
    std::fs::create_dir_all(&web).expect("web");
    write_manifest(
        &root,
        r#"{
          "repos": [
            { "id": "web", "root": "../web", "verification": [{ "id": "build", "command": "bun run build" }] }
          ],
          "verification": [{ "id": "shared", "command": "cargo test", "services": ["db"] }]
        }"#,
    );
    // Strict manifest validation rejects `../web` escaping and dangling `db`.
    assert!(load_workspace_manifest(&root).is_err());
    // P1 recipes keep their historical lenient behavior.
    let recipes = load_workspace_recipes(&root).expect("P1 compatible");
    assert_eq!(recipes.repos[0].root, web);
    assert_eq!(recipes.recipes_for_repo_id("web").unwrap()[0].id, "build");
}
