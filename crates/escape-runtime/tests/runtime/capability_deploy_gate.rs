//! Deploy capability gate: allowed iff the mission profile grants Deploy AND
//! the workspace manifest configures a service; mission-profile protected paths
//! keep the existing `capability_not_in_profile` denial.

use std::path::Path;
use std::sync::Arc;

use serde_json::{Value, json};

use crate::support::*;

fn write_manifest(root: &Path, contents: &str) {
    let dir = root.join(".escape-agent");
    std::fs::create_dir_all(&dir).expect("manifest dir");
    std::fs::write(dir.join("workspace.json"), contents).expect("manifest write");
}

fn manifest_with_service() -> String {
    json!({
        "version": 1,
        "repos": [{ "id": "escape", "root": "." }],
        "services": [{
            "id": "api",
            "repoID": "escape",
            "livePath": "var/live"
        }]
    })
    .to_string()
}

fn deploy_policy(error: &escape_tools::ToolError) -> Value {
    error.metadata.as_ref().expect("metadata")["policy"].clone()
}

#[tokio::test]
async fn deploy_denied_without_manifest_service() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let error = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": "deploy"}))
        .await
        .expect("bridge infrastructure")
        .expect_err("deploy without manifest service");
    let policy = deploy_policy(&error);
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["action"], "deploy");
    assert_eq!(policy["source"], "capability_profile");
    assert_eq!(policy["alternative"]["kind"], "delegate");
    assert_eq!(policy["alternative"]["agent"], "organizer");
    assert!(
        error.message.contains("workspace manifest service"),
        "{}",
        error.message
    );
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["reasonCode"], "capability_not_in_profile");
    assert_eq!(denied[0]["action"], "deploy");
    let rows = harness
        .store
        .list_policy_denied(Some(&harness.session), None, 10)
        .await
        .expect("policy audit rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reason_code, "capability_not_in_profile");
}

#[tokio::test]
async fn deploy_allowed_with_manifest_service_and_grant_then_denied_when_grant_removed() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        write_manifest(work, &manifest_with_service());
    })
    .await;
    let result = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": "deploy"}))
        .await
        .expect("bridge infrastructure");
    // D2 implements the deploy action: the call passes PDP and fails only on
    // missing required arguments without a policy denial.
    let error = result.expect_err("job deploy action requires serviceID");
    assert!(
        error
            .message
            .contains("missing required argument `serviceID`"),
        "{}",
        error.message
    );
    assert!(error.metadata.is_none(), "{:?}", error.metadata);
    assert!(harness.sink.data("policy.denied").is_empty());

    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("deploy grant"))
        .await
        .expect("mission");
    let mut profile = escape_runtime::mission::default_capability_profile();
    profile.grants.retain(|grant| grant.action != "deploy");
    harness
        .runtime
        .update_mission_capability(&mission.id, profile)
        .await
        .expect("narrow profile");
    let error = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": "deploy"}))
        .await
        .expect("bridge infrastructure")
        .expect_err("deploy grant removed");
    let policy = deploy_policy(&error);
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["action"], "deploy");
    assert_eq!(policy["source"], "capability_profile");
    assert_eq!(policy["alternative"]["kind"], "delegate");
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["reasonCode"], "capability_not_in_profile");
}

#[tokio::test]
async fn mission_profile_protected_paths_keep_capability_not_in_profile() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        write_manifest(work, &manifest_with_service());
    })
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("mission protected"))
        .await
        .expect("mission");
    let mut profile = escape_runtime::mission::default_capability_profile();
    profile.protected_paths = Some(vec!["secrets/**".to_owned()]);
    harness
        .runtime
        .update_mission_capability(&mission.id, profile)
        .await
        .expect("profile update");
    let error = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            true,
            "shell",
            json!({"command": "rm -f secrets/key.txt"}),
        )
        .await
        .expect("bridge infrastructure")
        .expect_err("mission protected path denies");
    let policy = deploy_policy(&error);
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["source"], "capability_profile");
    assert_eq!(policy["action"], "fs.write");
    assert_eq!(policy["resource"], "secrets/key.txt");
    assert!(
        error
            .message
            .contains("protected by the mission capability profile"),
        "{}",
        error.message
    );
    assert!(!error.message.contains("live_path_protected"));
}
