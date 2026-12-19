//! Effective mission capability profile: root vs child vs worker, explicit
//! delegation, ledger persistence across restart and computed tool lists.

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

fn profile(grants: Vec<CapabilityGrant>) -> CapabilityProfile {
    CapabilityProfile {
        version: 1,
        grants,
        protected_paths: None,
    }
}

async fn call_shell(
    runtime: &escape_runtime::Runtime,
    session: &str,
    command: &str,
) -> Result<escape_tools::ToolResult, escape_tools::ToolError> {
    runtime
        .mcp_bridge_call_tool(session, true, "shell", json!({ "command": command }))
        .await
        .expect("bridge infrastructure ok")
}

#[tokio::test]
async fn root_child_worker_profiles_delegation_and_restart_persistence() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("capability profile mission"))
        .await
        .expect("mission");
    harness
        .runtime
        .update_mission_capability(
            &mission.id,
            profile(vec![
                grant("fs.write", Some(&["crates/**"])),
                grant("fs.read", None),
                grant("git.read", None),
                grant("verify", None),
                grant("delegate", None),
            ]),
        )
        .await
        .expect("profile update");

    let root = harness
        .runtime
        .effective_capability_profile(&harness.session)
        .await
        .expect("root profile");
    assert!(root.has_mission);
    assert_eq!(root.mission_id.as_deref(), Some(mission.id.as_str()));
    assert!(root.is_primary);
    assert!(root.layers.is_empty());
    assert!(root.holds_action(escape_types::CapabilityAction::FsWrite));
    assert!(!root.holds_action(escape_types::CapabilityAction::Network));
    assert!(!root.holds_action(escape_types::CapabilityAction::ProcessExec));

    let child = create_child(&harness, &harness.session, "ses_cap_child", "general").await;
    let worker = create_child(&harness, &harness.session, "ses_cap_worker", "engineer").await;
    let child_profile = harness
        .runtime
        .effective_capability_profile(&child)
        .await
        .expect("child profile");
    assert!(!child_profile.is_primary);
    assert!(child_profile.layers.is_empty());
    let worker_profile = harness
        .runtime
        .effective_capability_profile(&worker)
        .await
        .expect("worker profile");
    assert!(!worker_profile.is_primary);
    // Non-primary children inherit the mission profile (role rules still apply).
    assert!(
        call_shell(&harness.runtime, &child, "git --version")
            .await
            .is_ok()
    );
    assert!(
        call_shell(&harness.runtime, &child, "cat hello.txt")
            .await
            .is_ok()
    );
    let denied = call_shell(&harness.runtime, &child, "echo nope")
        .await
        .expect_err("process.exec missing from mission profile");
    assert!(
        denied.message.contains("capability_not_in_profile"),
        "{}",
        denied.message
    );
    assert!(
        call_shell(&harness.runtime, &worker, "cat hello.txt")
            .await
            .is_ok()
    );

    // Explicit delegation intersects with the mission profile and scopes paths.
    harness
        .runtime
        .delegate_capabilities(
            &mission.id,
            &child,
            Some(&harness.session),
            vec![grant("fs.write", Some(&["crates/escape-tools/**"]))],
        )
        .await
        .expect("delegate");
    let delegated = harness
        .runtime
        .effective_capability_profile(&child)
        .await
        .expect("delegated profile");
    assert_eq!(delegated.layers.len(), 1);
    assert_eq!(delegated.layers[0].session_id, child);
    assert_eq!(
        delegated.grants,
        vec![grant("fs.write", Some(&["crates/escape-tools/**"]))]
    );
    let mut nd = harness
        .runtime
        .effective_capability_profile(&harness.session)
        .await
        .expect("root unaffected");
    assert!(nd.layers.is_empty());
    nd.layers.clear();
    assert!(
        call_shell(
            &harness.runtime,
            &child,
            "mkdir crates/escape-tools/delegated"
        )
        .await
        .is_ok()
    );
    let out_of_scope = call_shell(&harness.runtime, &child, "rm -f crates/other/ok.txt")
        .await
        .expect_err("delegation scope");
    assert!(
        out_of_scope.message.contains("capability_not_in_profile"),
        "{}",
        out_of_scope.message
    );
    let outside_base = call_shell(&harness.runtime, &child, "rm -f src/lib.rs")
        .await
        .expect_err("mission scope");
    assert!(
        outside_base.message.contains("capability_not_in_profile"),
        "{}",
        outside_base.message
    );
    let read_after_delegation = call_shell(&harness.runtime, &child, "cat hello.txt")
        .await
        .expect_err("delegation layer omits fs.read");
    assert!(
        read_after_delegation
            .message
            .contains("capability_not_in_profile"),
        "{}",
        read_after_delegation.message
    );

    // Delegation survives a runtime restart from the ledger.
    let restarted = harness.restart();
    let after_restart = restarted
        .effective_capability_profile(&child)
        .await
        .expect("profile after restart");
    assert_eq!(
        after_restart.mission_id.as_deref(),
        Some(mission.id.as_str())
    );
    assert_eq!(after_restart.layers, delegated.layers);
    assert_eq!(after_restart.grants, delegated.grants);
    let denied_after_restart = restarted
        .mcp_bridge_call_tool(
            &child,
            true,
            "shell",
            json!({"command": "rm -f src/lib.rs"}),
        )
        .await
        .expect("bridge")
        .expect_err("still denied after restart");
    assert!(
        denied_after_restart
            .message
            .contains("capability_not_in_profile"),
        "{}",
        denied_after_restart.message
    );
}

#[tokio::test]
async fn computed_tool_lists_follow_profile_and_preserve_primary_core() {
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("tool list"))
        .await
        .expect("mission");
    harness
        .runtime
        .update_mission_capability(&mission.id, profile(vec![grant("fs.read", None)]))
        .await
        .expect("profile update");
    harness.prompt("list tools").await;
    let request = harness
        .model
        .requests()
        .into_iter()
        .next()
        .expect("request");
    let names: Vec<&str> = request
        .tools
        .iter()
        .map(|tool| tool.name.as_str())
        .collect();
    for expected in ["read", "glob", "grep", "code_intel", "shell", "subagent"] {
        assert!(
            names.contains(&expected),
            "primary core/orchestration tool `{expected}` stays visible: {names:?}"
        );
    }
    for hidden in ["write", "edit", "patch", "symbol_edit"] {
        assert!(
            !names.contains(&hidden),
            "profile without fs.write hides `{hidden}`: {names:?}"
        );
    }

    let child = create_child(&harness, &harness.session, "ses_cap_list_child", "general").await;
    let child_defs = harness
        .runtime
        .mcp_bridge_tool_definitions(&child, false)
        .await
        .expect("child bridge definitions");
    let child_names: Vec<&str> = child_defs.iter().map(|def| def.name.as_str()).collect();
    assert!(
        !child_names.contains(&"subagent"),
        "child profile missing delegate hides subagent: {child_names:?}"
    );
    assert!(child_names.contains(&"roster"), "{child_names:?}");
    let root_defs = harness
        .runtime
        .mcp_bridge_tool_definitions(&harness.session, false)
        .await
        .expect("root bridge definitions");
    let root_names: Vec<&str> = root_defs.iter().map(|def| def.name.as_str()).collect();
    assert!(
        root_names.contains(&"subagent"),
        "primary core delegate stays visible on root: {root_names:?}"
    );
}
