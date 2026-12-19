//! `/root` cwd repo-root regression test (`docs/34` §4.3.2).

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

fn cd_verify_command() -> &'static str {
    if cfg!(windows) {
        "cd escape-agent; cargo test --help"
    } else {
        "cd escape-agent && cargo test --help"
    }
}

#[tokio::test]
async fn root_cwd_verification_resolves_cd_repo_not_bare_root_home() {
    let home = tempfile::tempdir().expect("temp home");
    let repo = home.path().join("escape-agent");
    std::fs::create_dir_all(&repo).expect("create temp repo");
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname = \"e\"\n").expect("write marker");
    let home_str = home.path().to_string_lossy().into_owned();
    let repo_str = repo.to_string_lossy().into_owned();

    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_cd_verify",
                json!({
                    "command": cd_verify_command(),
                    "workdir": home_str,
                    "expectation": expectation(),
                }),
            ),
            text_script("Verified repository under temp home."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
    )
    .await;

    harness.prompt("verify from parent cwd").await;
    assert!(harness.sink.has("session.execution.succeeded"));
    assert_eq!(harness.model.calls(), 2);
    let rows = harness
        .store
        .list_verifications(Some(&repo_str), None, None, 10)
        .await
        .expect("repo verifications");
    assert_eq!(rows.len(), 1, "expected verification under {repo_str}");
    assert_eq!(rows[0].repo_root, repo_str);
    let bare = harness
        .store
        .list_verifications(Some(&home_str), None, None, 10)
        .await
        .expect("bare parent verifications");
    assert!(
        bare.is_empty(),
        "must never file verification under bare parent {home_str}"
    );
}
