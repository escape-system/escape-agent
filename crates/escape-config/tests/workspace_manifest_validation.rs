//! Workspace manifest validation failures (`docs/34-mission-runtime.md` §6.1).

#![allow(clippy::too_many_lines)]

use std::path::Path;

use escape_config::{WorkspaceError, load_workspace_manifest};

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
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
fn version_must_be_one_when_present() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();
    write_manifest(root, r#"{ "version": 2 }"#);
    let error = load_workspace_manifest(root).expect_err("version 2 rejected");
    assert!(matches!(error, WorkspaceError::Validation(_)));
    assert!(
        error
            .to_string()
            .contains("unsupported workspace manifest version 2")
    );

    write_manifest(root, r#"{ "version": 0 }"#);
    assert!(load_workspace_manifest(root).is_err());

    write_manifest(root, r#"{ "version": 1 }"#);
    assert_eq!(load_workspace_manifest(root).expect("version 1").version, 1);

    // Missing version is accepted as 1 for P1 compatibility.
    write_manifest(root, r#"{ "repos": [] }"#);
    let manifest = load_workspace_manifest(root).expect("missing version");
    assert_eq!(manifest.version, 1);

    write_manifest(root, r#"{ "version": "one" }"#);
    let error = load_workspace_manifest(root).expect_err("wrong type");
    assert!(matches!(error, WorkspaceError::Validation(_)));
}

#[test]
fn duplicate_ids_are_rejected() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();

    validation_error(
        root,
        r#"{
          "repos": [
            { "id": "same", "root": "." },
            { "id": "same", "root": "other" }
          ]
        }"#,
        "duplicate repository id `same`",
    );

    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [
            { "id": "dup", "repoID": "repo", "livePath": "live/a" },
            { "id": "dup", "repoID": "repo", "livePath": "live/b" }
          ]
        }"#,
        "duplicate service id `dup`",
    );

    validation_error(
        root,
        r#"{
          "repos": [
            {
              "id": "repo",
              "root": ".",
              "verification": [
                { "id": "dup", "command": "echo a" },
                { "id": "dup", "command": "echo b" }
              ]
            }
          ]
        }"#,
        "duplicate recipe id `dup`",
    );

    validation_error(
        root,
        r#"{
          "verification": [
            { "id": "dup", "command": "echo a" },
            { "id": "dup", "command": "echo b" }
          ]
        }"#,
        "duplicate recipe id `dup`",
    );

    validation_error(
        root,
        r#"{ "repos": [{ "id": "", "root": "." }] }"#,
        "repository entry requires a non-empty id",
    );
    validation_error(
        root,
        r#"{ "repos": [{ "id": "repo", "root": "." }], "services": [{ "repoID": "repo", "livePath": "live" }] }"#,
        "service entry requires a non-empty id",
    );
    validation_error(
        root,
        r#"{ "repos": [{ "id": "repo", "root": "." }], "services": [{ "id": "svc", "livePath": "live" }] }"#,
        "repoID must not be empty",
    );
}

#[test]
fn dangling_repo_and_service_references_are_rejected() {
    let temp = tempfile::tempdir().expect("temp dir");
    let root = temp.path();
    std::fs::create_dir_all(root.join("live")).expect("live dir");

    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": "." }],
          "services": [{ "id": "api", "repoID": "missing", "livePath": "live/api" }]
        }"#,
        "service `api`: unknown repoID `missing`",
    );

    validation_error(
        root,
        r#"{
          "repos": [{ "id": "repo", "root": ".", "services": ["missing"] }]
        }"#,
        "repository `repo` references unknown service `missing`",
    );

    validation_error(
        root,
        r#"{
          "repos": [
            {
              "id": "repo",
              "root": ".",
              "verification": [{ "id": "r1", "command": "true", "services": ["missing"] }]
            }
          ]
        }"#,
        "recipe `r1` references unknown service `missing`",
    );

    validation_error(
        root,
        r#"{
          "verification": [{ "id": "top", "command": "true", "services": ["missing"] }]
        }"#,
        "recipe `top` references unknown service `missing`",
    );

    // Valid references pass (repo service list + recipe service list + repoID).
    write_manifest(
        root,
        r#"{
          "repos": [
            {
              "id": "repo",
              "root": ".",
              "services": ["api"],
              "verification": [
                { "id": "r1", "command": "true", "services": ["api"] }
              ]
            }
          ],
          "services": [
            { "id": "api", "repoID": "repo", "livePath": "live/api" }
          ],
          "verification": [{ "id": "top", "command": "true", "services": ["api"] }]
        }"#,
    );
    let manifest = load_workspace_manifest(root).expect("valid refs");
    assert_eq!(manifest.services.len(), 1);
}
