//! Workspace manifest live/protected path protections in the capability PDP:
//! side-effect denials (`live_path_protected`, `manifest_live_path`, `job`
//! deploy alternative), durable `policy.denied` + audit rows, DB/WAL/SHM
//! patterns, service live paths and read-only core preservation.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::support::*;

fn manifest_with_service() -> String {
    json!({
        "version": 1,
        "repos": [{
            "id": "escape",
            "root": ".",
            "verification": [],
            "protectedPaths": ["crate_secrets/**"]
        }],
        "protectedPaths": ["**/*.pem"],
        "livePaths": ["var/lib/escape/**"],
        "services": [{
            "id": "api",
            "repoID": "escape",
            "livePath": "var/live"
        }],
        "budgets": {}
    })
    .to_string()
}

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

fn setup_manifest_files(work: &Path) {
    write_manifest(work, &manifest_with_service());
    for (path, content) in [
        ("var/lib/escape/escape.sqlite", "db"),
        ("var/lib/escape/live.txt", "live data"),
        ("crate_secrets/key.txt", "secret"),
        ("certs/server.pem", "pem"),
    ] {
        let file = work.join(path);
        std::fs::create_dir_all(file.parent().expect("parent")).expect("dirs");
        std::fs::write(file, content).expect("file");
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn manifest_live_and_protected_paths_deny_write_edit_and_allow_read() {
    let scripts = vec![
        named_tool_script(
            "read",
            "call_read_live",
            json!({
                "path": "var/lib/escape/live.txt",
                "expectation": expectation(),
            }),
        ),
        text_script("read ok"),
        named_tool_script(
            "write",
            "call_write_live",
            json!({
                "path": "var/lib/escape/escape.sqlite",
                "content": "overwrite",
                "expectation": expectation(),
            }),
        ),
        text_script("write done"),
        named_tool_script(
            "edit",
            "call_edit_protected",
            json!({
                "path": "crate_secrets/key.txt",
                "oldString": "secret",
                "newString": "changed",
                "expectation": expectation(),
            }),
        ),
        text_script("edit done"),
    ];
    let harness = Harness::new_with_setup(
        scripts,
        Arc::new(AllowAll),
        json!({}),
        None,
        setup_manifest_files,
    )
    .await;
    harness.prompt("read the live file").await;
    harness.prompt("overwrite the live db").await;
    harness.prompt("edit the protected file").await;

    let successes = harness.sink.data("session.tool.success");
    assert!(
        successes
            .iter()
            .any(|success| success["id"] == "call_read_live"),
        "read-only access stays allowed: {successes:?}"
    );
    let failures = harness.sink.data("session.tool.failed");
    let write_failure = failures
        .iter()
        .find(|failure| failure["id"] == "call_write_live")
        .expect("write denial failure");
    assert_eq!(write_failure["error"]["type"], "PermissionDeniedError");
    let message = write_failure["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("reason_code=live_path_protected")
            && message.contains("Use Safe deploy (job deploy)."),
        "{message}"
    );
    let policy = &write_failure["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "live_path_protected");
    assert_eq!(policy["source"], "manifest_live_path");
    assert_eq!(policy["action"], "fs.write");
    assert_eq!(policy["resource"], "var/lib/escape/escape.sqlite");
    assert_eq!(policy["alternative"]["kind"], "tool");
    assert_eq!(policy["alternative"]["tool"], "job");
    assert_eq!(
        policy["alternative"]["description"],
        "Use Safe deploy (job deploy)."
    );

    let edit_failure = failures
        .iter()
        .find(|failure| failure["id"] == "call_edit_protected")
        .expect("edit denial failure");
    assert_eq!(
        edit_failure["metadata"]["policy"]["reasonCode"],
        "live_path_protected"
    );
    assert_eq!(
        edit_failure["metadata"]["policy"]["resource"],
        "crate_secrets/key.txt"
    );
    assert_eq!(
        edit_failure["metadata"]["policy"]["source"],
        "manifest_live_path"
    );
    assert_eq!(failures.len(), 2, "{failures:?}");

    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 2, "{denied:?}");
    assert!(denied.iter().all(|data| {
        data["reasonCode"] == "live_path_protected"
            && data["source"] == "manifest_live_path"
            && data["alternative"]["tool"] == "job"
    }));
    assert!(
        denied
            .iter()
            .any(|data| data["toolCallID"] == "call_write_live")
    );
    assert!(
        denied
            .iter()
            .any(|data| data["toolCallID"] == "call_edit_protected")
    );

    let mission = harness
        .runtime
        .active_mission(&harness.session)
        .await
        .expect("mission query")
        .expect("active mission");
    let rows = harness
        .store
        .list_policy_denied(Some(&harness.session), Some(&mission.id), 10)
        .await
        .expect("policy audit rows");
    assert_eq!(rows.len(), 2, "{rows:?}");
    for row in &rows {
        assert_eq!(row.reason_code, "live_path_protected");
        assert_eq!(row.source, "manifest_live_path");
        let alternative = row.alternative_json.as_deref().expect("alternative");
        assert!(
            alternative.contains("job") && alternative.contains("Safe deploy"),
            "{alternative}"
        );
    }
    assert_eq!(
        std::fs::read_to_string(harness.work.join("var/lib/escape/escape.sqlite"))
            .expect("db file"),
        "db",
        "denied write must not execute"
    );
}

async fn expect_live_denial(
    runtime: &escape_runtime::Runtime,
    session: &str,
    tool: &str,
    input: Value,
    expected_resource: &str,
) {
    let error = runtime
        .mcp_bridge_call_tool(session, true, tool, input)
        .await
        .expect("bridge infrastructure")
        .expect_err("manifest path must deny side effect");
    let policy = error.metadata.as_ref().expect("metadata")["policy"].clone();
    assert_eq!(
        policy["reasonCode"], "live_path_protected",
        "{tool}: {policy}"
    );
    assert_eq!(policy["source"], "manifest_live_path", "{tool}: {policy}");
    assert_eq!(policy["action"], "fs.write", "{tool}: {policy}");
    assert_eq!(policy["resource"], expected_resource, "{tool}: {policy}");
    assert_eq!(policy["alternative"]["kind"], "tool");
    assert_eq!(policy["alternative"]["tool"], "job");
    assert!(
        error.message.contains("reason_code=live_path_protected"),
        "{}",
        error.message
    );
}

#[tokio::test]
async fn manifest_live_paths_deny_shell_job_protected_and_db_sidecars() {
    let harness = Harness::new_with_setup(
        vec![],
        Arc::new(AllowAll),
        json!({}),
        None,
        setup_manifest_files,
    )
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("manifest paths"))
        .await
        .expect("mission");

    expect_live_denial(
        &harness.runtime,
        &harness.session,
        "shell",
        json!({"command": "rm -f var/lib/escape/escape.sqlite"}),
        "var/lib/escape/escape.sqlite",
    )
    .await;
    expect_live_denial(
        &harness.runtime,
        &harness.session,
        "job",
        json!({"action": "queue", "command": "rm -f var/lib/escape/escape.sqlite-wal"}),
        "var/lib/escape/escape.sqlite-wal",
    )
    .await;
    expect_live_denial(
        &harness.runtime,
        &harness.session,
        "shell",
        json!({"command": "rm -f certs/server.pem"}),
        "certs/server.pem",
    )
    .await;
    expect_live_denial(
        &harness.runtime,
        &harness.session,
        "shell",
        json!({"command": "rm -f var/live/app"}),
        "var/live/app",
    )
    .await;
    for path in ["state/app.db", "state/app.db-wal", "state/app.db-shm"] {
        expect_live_denial(
            &harness.runtime,
            &harness.session,
            "shell",
            json!({"command": format!("rm -f {path}")}),
            path,
        )
        .await;
    }
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 7, "{denied:?}");
    assert!(
        denied
            .iter()
            .all(|data| data["reasonCode"] == "live_path_protected")
    );
    let rows = harness
        .store
        .list_policy_denied(Some(&harness.session), Some(&mission.id), 20)
        .await
        .expect("audit rows");
    assert_eq!(rows.len(), 7, "{rows:?}");
    assert!(
        rows.iter()
            .all(|row| row.reason_code == "live_path_protected")
    );

    let read = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            true,
            "shell",
            json!({"command": "cat var/lib/escape/live.txt"}),
        )
        .await
        .expect("bridge")
        .expect("core fs.read remains allowed on live paths");
    assert!(
        read.output.unwrap_or_default().contains("live data"),
        "read command should execute"
    );
}
