//! Single PDP decisions: AST/path-aware gating, structured denials, durable
//! `policy.denied` + audit rows, core preservation at L4 and MCP parity.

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
async fn capability_denial_emits_once_with_metadata_and_audit_row() {
    let harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "shell",
                "call_git_commit",
                json!({"command": "env FOO=1 timeout 5 bash -lc 'git commit -m x'", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_git_status",
                json!({"command": "git --version", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
        |_| {},
    )
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("pdp denial"))
        .await
        .expect("mission");
    harness
        .runtime
        .update_mission_capability(&mission.id, profile(vec![grant("git.read", None)]))
        .await
        .expect("profile");
    harness.prompt("commit via shell").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["id"], "call_git_commit");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    let message = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        message.contains("capability_not_in_profile")
            && message.contains(
                "Delegate the task to an organizer or update the mission capability profile."
            ),
        "{message}"
    );
    let policy = &failures[0]["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["source"], "capability_profile");
    assert_eq!(policy["action"], "fs.write");
    assert_eq!(policy["alternative"]["kind"], "delegate");
    assert_eq!(policy["alternative"]["agent"], "organizer");
    let denied = harness.sink.data("policy.denied");
    assert_eq!(
        denied.len(),
        1,
        "one durable policy.denied per denial: {denied:?}"
    );
    assert_eq!(denied[0]["reasonCode"], "capability_not_in_profile");
    assert_eq!(denied[0]["source"], "capability_profile");
    assert_eq!(denied[0]["toolCallID"], "call_git_commit");
    let rows = harness
        .store
        .list_policy_denied(Some(&harness.session), Some(&mission.id), 10)
        .await
        .expect("audit rows");
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].reason_code, "capability_not_in_profile");
    assert_eq!(rows[0].source, "capability_profile");
    assert_eq!(
        rows[0]
            .alternative_json
            .as_deref()
            .map(|raw| raw.contains("organizer")),
        Some(true)
    );
    let ledger = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    assert!(ledger.iter().any(|event| event.kind == "policy.denied"));
    // Core git.read is preserved at primary even with the narrowed profile.
    let successes = harness.sink.data("session.tool.success");
    assert!(
        successes
            .iter()
            .any(|success| success["id"] == "call_git_status"),
        "{successes:?}"
    );
    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    let part = assistants[0]["content"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "call_git_commit")
        .expect("tool part");
    assert_eq!(
        part["state"]["metadata"]["policy"]["reasonCode"],
        "capability_not_in_profile"
    );
}

#[tokio::test]
async fn root_core_actions_survive_stripped_profiles_and_non_core_is_gated() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        std::fs::create_dir_all(work.join("crates/escape-tools")).expect("dirs");
    })
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("stripped"))
        .await
        .expect("mission");
    harness
        .runtime
        .update_mission_capability(&mission.id, profile(Vec::new()))
        .await
        .expect("empty profile");
    // Primary core fs.read / git.read / verify are never removed by profile.
    let cat = call_shell(&harness.runtime, &harness.session, "cat hello.txt")
        .await
        .expect("core fs.read via shell");
    let text = cat.output.unwrap_or_default();
    assert!(text.contains("hello world"), "{text}");
    assert!(
        call_shell(&harness.runtime, &harness.session, "git --version")
            .await
            .is_ok()
    );
    assert!(
        call_shell(&harness.runtime, &harness.session, "cargo test --help")
            .await
            .is_ok()
    );
    // Non-core actions are denied with structured reason + alternative.
    for (command, action) in [
        ("echo hi", "process.exec"),
        ("curl https://example.invalid", "network"),
        ("git commit -m x", "fs.write"),
        ("rm -f crates/escape-tools/x.txt", "fs.write"),
    ] {
        let error = call_shell(&harness.runtime, &harness.session, command)
            .await
            .expect_err("profile should deny");
        let policy = error.metadata.expect("metadata")["policy"].clone();
        assert_eq!(
            policy["reasonCode"], "capability_not_in_profile",
            "{command}: {policy}"
        );
        assert_eq!(policy["action"], action, "{command}: {policy}");
        assert_eq!(policy["source"], "capability_profile");
        assert_eq!(policy["alternative"]["kind"], "delegate");
        assert_eq!(policy["alternative"]["agent"], "organizer");
        assert!(
            error.message.contains("capability_not_in_profile"),
            "{}",
            error.message
        );
    }
    // Deploy always requires a workspace manifest service (P2 manifest absent).
    let deploy = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": "deploy"}))
        .await
        .expect("bridge")
        .expect_err("deploy gated without manifest");
    let policy = deploy.metadata.expect("metadata")["policy"].clone();
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["action"], "deploy");
}

#[tokio::test]
async fn profile_scoped_write_and_patch_gating_on_paths_and_network() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        std::fs::create_dir_all(work.join("crates/escape-tools")).expect("dirs");
        std::fs::create_dir_all(work.join("docs")).expect("docs");
    })
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("scoped"))
        .await
        .expect("mission");
    harness
        .runtime
        .update_mission_capability(
            &mission.id,
            profile(vec![
                grant("fs.write", Some(&["crates/**"])),
                grant("network", None),
            ]),
        )
        .await
        .expect("profile");
    // Shell write within scope allowed; outside scope denied.
    call_shell(
        &harness.runtime,
        &harness.session,
        "mkdir crates/escape-tools/delegated",
    )
    .await
    .expect("in-scope shell write");
    let out_of_scope = call_shell(&harness.runtime, &harness.session, "rm -f docs/x.md")
        .await
        .expect_err("out-of-scope shell write");
    let policy = out_of_scope.metadata.expect("metadata")["policy"].clone();
    assert_eq!(policy["reasonCode"], "capability_not_in_profile");
    assert_eq!(policy["action"], "fs.write");
    // xargs nested command is parsed and gated.
    let nested = call_shell(&harness.runtime, &harness.session, "xargs rm -f docs/x.md")
        .await
        .expect_err("nested xargs write");
    assert!(
        nested.message.contains("capability_not_in_profile"),
        "{}",
        nested.message
    );
    // Patch target headers are parsed per target.
    let patch_data = json!({
        "patchText": "*** Begin Patch\n*** Update File: docs/x.md\n@@\n-a\n+b\n*** End Patch\n"
    });
    let patch_err = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, false, "patch", patch_data)
        .await
        .expect("bridge infra")
        .expect_err("patch not exposed by bridge");
    assert!(
        patch_err.message.contains("not enabled")
            || patch_err.message.contains("capability_not_in_profile"),
        "{}",
        patch_err.message
    );
}

#[tokio::test]
async fn primary_core_tools_survive_complex_l4_with_structured_mutation_denial() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_l4_shell",
                json!({"command": "cat hello.txt", "expectation": expectation()}),
            ),
            named_tool_script(
                "write",
                "call_l4_write",
                json!({"path": "docs/x.md", "content": "no", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": {"enabled": true, "level": 4},
                        "rootTools": "readonly"
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch flags");
    harness.prompt("complex l4 capability preservation").await;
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
    for expected in [
        "read",
        "glob",
        "grep",
        "code_intel",
        "shell",
        "job",
        "subagent",
    ] {
        assert!(
            names.contains(&expected),
            "L4 keeps `{expected}`: {names:?}"
        );
    }
    for hidden in ["write", "edit", "patch", "symbol_edit"] {
        assert!(!names.contains(&hidden), "L4 hides `{hidden}`: {names:?}");
    }
    let successes = harness.sink.data("session.tool.success");
    assert!(
        successes
            .iter()
            .any(|success| success["id"] == "call_l4_shell")
    );
    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["id"], "call_l4_write");
    assert_eq!(failures[0]["error"]["type"], "ComplexModePolicyError");
    let policy = &failures[0]["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "complex_side_effect_denied");
    assert_eq!(policy["source"], "complex");
    assert_eq!(policy["alternative"]["kind"], "delegate");
    assert_eq!(policy["alternative"]["agent"], "organizer");
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["reasonCode"], "complex_side_effect_denied");
}
