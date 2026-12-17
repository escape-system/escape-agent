//! `/root` cwd repo-root regression test (`docs/34` §4.3.2).

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn root_cwd_verification_resolves_cd_repo_not_bare_root_home() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_cd_verify",
                json!({
                    "command": "cd escape-agent && cargo test --help >/dev/null",
                    "workdir": "/root",
                    "expectation": expectation(),
                }),
            ),
            text_script("Verified repository under /root."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
    )
    .await;

    harness.prompt("verify from root cwd").await;
    assert!(harness.sink.has("session.execution.succeeded"));
    assert_eq!(harness.model.calls(), 2);
    let rows = harness
        .store
        .list_verifications(Some("/root/escape-agent"), None, None, 10)
        .await
        .expect("repo verifications");
    assert_eq!(
        rows.len(),
        1,
        "expected verification under /root/escape-agent"
    );
    assert_eq!(rows[0].repo_root, "/root/escape-agent");
    let bare = harness
        .store
        .list_verifications(Some("/root"), None, None, 10)
        .await
        .expect("bare root verifications");
    assert!(
        bare.is_empty(),
        "must never file verification under bare /root"
    );
}
