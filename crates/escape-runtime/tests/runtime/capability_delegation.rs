//! Subagent spawn `capabilities` delegation input: validated against the
//! parent's effective profile, recorded in the ledger, and denying escalation.

use std::sync::Arc;

use escape_types::{CapabilityGrant, CapabilityProfile};
use serde_json::json;

use crate::support::*;

fn grant(action: &str, paths: Option<&[&str]>) -> CapabilityGrant {
    CapabilityGrant {
        action: action.to_owned(),
        paths: paths.map(|items| items.iter().map(|s| (*s).to_owned()).collect()),
        commands: None,
    }
}

#[tokio::test]
async fn spawn_capabilities_are_recorded_scoped_and_denied_when_parent_lacks_action() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "subagent",
                "call_spawn_scoped",
                json!({
                    "agent": "general",
                    "description": "scoped worker",
                    "prompt": "do scoped work",
                    "background": false,
                    "capabilities": [
                        {"action": "fs.write", "paths": ["crates/escape-tools/**"]}
                    ],
                    "expectation": expectation()
                }),
            ),
            text_script("child done"),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
        |work| {
            std::fs::create_dir_all(work.join("crates/escape-tools")).expect("dirs");
        },
    )
    .await;
    harness.prompt("spawn scoped child").await;
    assert!(
        !harness.sink.has("session.tool.failed"),
        "scoped spawn succeeds: {:?}",
        harness.sink.data("session.tool.failed")
    );
    let children = child_sessions(&harness.store, &harness.session).await;
    assert_eq!(children.len(), 1, "{children:?}");
    let child = children[0].clone();
    let profile = harness
        .runtime
        .effective_capability_profile(&child)
        .await
        .expect("child profile");
    assert_eq!(profile.layers.len(), 1);
    assert_eq!(profile.layers[0].session_id, child);
    assert_eq!(
        profile.grants,
        vec![grant("fs.write", Some(&["crates/escape-tools/**"]))]
    );
    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("mission query")
        .expect("mission recorded for delegation");
    let events = harness
        .store
        .mission_events(&mission.id, 0, 100)
        .await
        .expect("events");
    assert!(
        events.iter().any(|event| {
            event.kind == "mission.capability.delegated"
                && event.data["sessionID"] == child.as_str()
        }),
        "delegation event recorded"
    );
    // Delegation scope is enforced on the child.
    let scope_err = harness
        .runtime
        .mcp_bridge_call_tool(
            &child,
            true,
            "shell",
            json!({"command": "rm -f crates/other/x.txt"}),
        )
        .await
        .expect("bridge")
        .expect_err("out of delegated scope");
    assert!(
        scope_err.message.contains("capability_not_in_profile"),
        "{}",
        scope_err.message
    );
    let ok = harness
        .runtime
        .mcp_bridge_call_tool(
            &child,
            true,
            "shell",
            json!({"command": "mkdir crates/escape-tools/delegated"}),
        )
        .await
        .expect("bridge");
    assert!(ok.is_ok(), "{ok:?}");
}

#[tokio::test]
async fn spawn_capabilities_escalation_is_denied_with_structured_policy_event() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_spawn_network",
                json!({
                    "agent": "general",
                    "description": "escalation",
                    "prompt": "do network work",
                    "background": false,
                    "capabilities": ["network"],
                    "expectation": expectation()
                }),
            ),
            text_script("root handled denial"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("delegation deny"))
        .await
        .expect("mission");
    harness
        .runtime
        .update_mission_capability(
            &mission.id,
            CapabilityProfile {
                version: 1,
                grants: vec![
                    grant("fs.read", None),
                    grant("fs.search", None),
                    grant("git.read", None),
                    grant("verify", None),
                    grant("delegate", None),
                ],
                protected_paths: None,
            },
        )
        .await
        .expect("profile");
    harness.prompt("try escalating").await;
    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["id"], "call_spawn_network");
    assert_eq!(failures[0]["error"]["type"], "ToolError");
    let message = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("capability_not_in_profile")
            && message.contains("Delegate the task to an organizer"),
        "{message}"
    );
    let policy = &failures[0]["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["source"], "capability_profile");
    assert_eq!(policy["action"], "network");
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["reasonCode"], "capability_not_in_profile");
    assert!(
        child_sessions(&harness.store, &harness.session)
            .await
            .is_empty()
    );
}
