
// POSIX pipelines (`tail`/`head`) evaluated by the real shell.
#[cfg(unix)]
#[tokio::test]
async fn explore_builtin_shell_search_denial_is_structured_and_pipelines_allowed() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_explore_rg_structured",
                json!({"command": "rg -n missing_fn .", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_pipe_cargo",
                json!({"command": "cargo test 2>&1 | tail -n 20", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_pipe_git",
                json!({"command": "git log | head -n 20", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({"permissions_policy": {"shell_search_policy": "deny_readonly"}}),
        None,
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                agent: Some("explore".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch explore agent");

    harness.prompt("inspect").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "only rg is denied: {failures:?}");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    let msg = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("Use structured tools (`read`, `glob`, `grep`, `code_intel`")
            && msg.contains(
                "[reason_code=shell_search_builtin_deny; Use code_intel/read/glob/grep for search.]"
            ),
        "builtin deny message keeps hint and appends reason/alternative: {msg}"
    );
    let policy = &failures[0]["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "shell_search_builtin_deny");
    assert_eq!(policy["source"], "builtin");
    assert_eq!(policy["alternative"]["kind"], "tool");
    assert_eq!(policy["alternative"]["tool"], "code_intel");
    assert_eq!(
        policy["alternative"]["description"],
        "Use code_intel/read/glob/grep for search."
    );
    let denied = harness.sink.data("policy.denied");
    assert_eq!(
        denied.len(),
        1,
        "builtin shell deny emits exactly one policy.denied: {denied:?}"
    );
    assert_eq!(denied[0]["toolCallID"], "call_explore_rg_structured");
    assert_eq!(denied[0]["reasonCode"], "shell_search_builtin_deny");
    assert_eq!(denied[0]["source"], "builtin");
    assert_eq!(denied[0]["alternative"]["tool"], "code_intel");
    let successes = harness.sink.data("session.tool.success");
    assert_eq!(
        successes.len(),
        2,
        "cargo/git piped stream shapers stay allowed: {successes:?}"
    );
}

#[tokio::test]
async fn explore_session_permission_override_can_allow_denied_shell_search() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_override_cat",
                json!({"command": "cat hello.txt", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        Some(json!([{"action": "shell", "resource": "cat *", "effect": "allow"}])),
    )
    .await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                agent: Some("explore".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch explore agent");

    harness.prompt("read hello via allowed override").await;

    assert!(
        !harness.sink.has("session.tool.failed"),
        "session permission override must allow cat: {:?}",
        harness.sink.data("session.tool.failed")
    );
    let successes = harness.sink.data("session.tool.success");
    assert_eq!(successes.len(), 1, "{successes:?}");
    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    let part = assistants[0]["content"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "call_override_cat")
        .expect("tool part");
    let text = part["state"]["content"][0]["text"]
        .as_str()
        .unwrap_or_default();
    assert!(text.contains("hello world"), "{text}");
}

#[tokio::test]
async fn secret_guard_denial_is_structured_emitted_once_and_persisted() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "read",
                "call_secret_read",
                json!({"path": "/root/.config/escape-agent/antigravity-accounts.json", "expectation": expectation()}),
            ),
            text_script("blocked"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("read protected").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["error"]["type"], "PolicyGuardError");
    let msg = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("Blocked by deterministic pre_tool_use policy")
            && msg.contains("[reason_code=protected_artifact; Protected credential artifacts cannot be accessed by tools.]"),
        "{msg}"
    );
    let policy = &failures[0]["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "protected_artifact");
    assert_eq!(policy["source"], "sandbox");
    assert_eq!(policy["action"], "fs.read");
    assert_eq!(policy["tool"], "read");
    assert_eq!(policy["alternative"]["kind"], "none");
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["reasonCode"], "protected_artifact");
    assert_eq!(denied[0]["toolCallID"], "call_secret_read");
    assert_eq!(denied[0]["source"], "sandbox");
    assert!(denied[0].get("missionID").is_none());
    assert!(!denied[0].to_string().contains("null"));
    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    let part = assistants[0]["content"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "call_secret_read")
        .expect("tool part");
    assert_eq!(
        part["state"]["metadata"]["policy"]["reasonCode"],
        "protected_artifact"
    );
}

#[tokio::test]
async fn shell_guard_denial_is_structured_and_emits_policy_denied() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_hardline",
                json!({"command": "rm -rf /", "expectation": expectation()}),
            ),
            text_script("blocked"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("dangerous shell").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1, "{failures:?}");
    assert_eq!(failures[0]["error"]["type"], "PolicyGuardError");
    let msg = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("Blocked by hardline safety guard")
            && msg.contains("[reason_code=shell_guard_denied;"),
        "{msg}"
    );
    let policy = &failures[0]["metadata"]["policy"];
    assert_eq!(policy["reasonCode"], "shell_guard_denied");
    assert_eq!(policy["source"], "builtin");
    assert_eq!(policy["action"], "process.exec");
    assert_eq!(policy["resource"], "rm -rf /");
    assert_eq!(policy["alternative"]["kind"], "none");
    let denied = harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "{denied:?}");
    assert_eq!(denied[0]["reasonCode"], "shell_guard_denied");
    assert_eq!(denied[0]["toolCallID"], "call_hardline");
    assert_eq!(denied[0]["tool"], "shell");
}

#[tokio::test]
async fn complex_l4_mcp_bridge_exposes_core_tools_and_denies_mutations_structurally() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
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
        .expect("patch L4 flags");

    let definitions = harness
        .runtime
        .mcp_bridge_tool_definitions(&harness.session, true)
        .await
        .expect("bridge definitions");
    let names: Vec<&str> = definitions.iter().map(|def| def.name.as_str()).collect();
    for expected in ["subagent", "roster", "key_health", "shell", "job"] {
        assert!(
            names.contains(&expected),
            "L4 bridge must retain core/direct tool `{expected}`: {names:?}"
        );
    }
    for forbidden in ["write", "edit", "patch", "symbol_edit"] {
        assert!(
            !names.contains(&forbidden),
            "L4 bridge must not expose mutation tool `{forbidden}`: {names:?}"
        );
    }

    let health = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            true,
            "shell",
            json!({"command": "echo mcp-core"}),
        )
        .await
        .expect("bridge call result")
        .expect("L4 bridge shell remains available");
    let shell_text = health
        .output
        .clone()
        .or_else(|| health.content.map(|v| v.to_string()))
        .unwrap_or_default();
    assert!(shell_text.contains("mcp-core"), "{shell_text}");

    let err = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            true,
            "write",
            json!({"path": "bridge-blocked.txt", "content": "no"}),
        )
        .await
        .expect("bridge call result")
        .expect_err("L4 bridge write must be denied");
    assert!(
        err.message
            .contains("[reason_code=complex_side_effect_denied; Delegate the edit.]"),
        "{}",
        err.message
    );
    let policy = &err.metadata.expect("bridge denial metadata")["policy"];
    assert_eq!(policy["reasonCode"], "complex_side_effect_denied");
    assert_eq!(policy["tool"], "write");
    assert_eq!(policy["action"], "fs.write");
    assert_eq!(policy["source"], "complex");
    assert_eq!(policy["alternative"]["kind"], "delegate");
    assert_eq!(policy["alternative"]["agent"], "organizer");
    assert!(
        !harness.work.join("bridge-blocked.txt").exists(),
        "denied bridge write must not touch the workspace"
    );

    let denied = harness.sink.data("policy.denied");
    assert_eq!(
        denied.len(),
        1,
        "bridge mutation denial emits exactly one policy.denied: {denied:?}"
    );
    assert_eq!(denied[0]["tool"], "write");
    assert_eq!(denied[0]["reasonCode"], "complex_side_effect_denied");
    assert!(denied[0].get("toolCallID").is_none());
    assert!(denied[0].get("assistantMessageID").is_none());
    assert!(denied[0].get("missionID").is_none());
    assert!(!denied[0].to_string().contains("null"));
}

#[tokio::test]
async fn mcp_bridge_full_tool_set_matches_native_policy_and_root_restrictions() {
    // Basic/full root: bridge-only definitions must exactly match the native
    // model-facing tool list (including direct workspace tools).
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("list tools").await;
    let native_names: Vec<String> = harness.model.requests()[0]
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    let bridge_defs = harness
        .runtime
        .mcp_bridge_tool_definitions(&harness.session, true)
        .await
        .expect("bridge definitions");
    let mut bridge_names: Vec<String> = bridge_defs.iter().map(|def| def.name.clone()).collect();
    let mut expected = native_names.clone();
    bridge_names.sort();
    expected.sort();
    assert_eq!(
        bridge_names, expected,
        "bridge-only tool set must mirror the native harness tool set"
    );
    for expected_tool in [
        "read",
        "glob",
        "grep",
        "code_intel",
        "edit",
        "patch",
        "symbol_edit",
        "write",
        "shell",
        "subagent",
        "job",
    ] {
        assert!(
            bridge_names.iter().any(|name| name == expected_tool),
            "bridge-only mode must expose `{expected_tool}`: {bridge_names:?}"
        );
    }

    // Complex L4 readonly root: direct mutations stay hidden from both native
    // and bridge-only tool sets, while core read/search/shell/job remain.
    let restricted = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    restricted
        .store
        .patch_session(
            &restricted.session,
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
        .expect("patch L4 readonly flags");
    restricted.prompt("list restricted tools").await;
    let native_names: Vec<String> = restricted.model.requests()[0]
        .tools
        .iter()
        .map(|tool| tool.name.clone())
        .collect();
    let bridge_defs = restricted
        .runtime
        .mcp_bridge_tool_definitions(&restricted.session, true)
        .await
        .expect("restricted bridge definitions");
    let mut bridge_names: Vec<String> = bridge_defs.iter().map(|def| def.name.clone()).collect();
    let mut expected = native_names;
    bridge_names.sort();
    expected.sort();
    assert_eq!(bridge_names, expected, "L4 readonly bridge/native parity");
    for hidden in ["write", "edit", "patch", "symbol_edit"] {
        assert!(
            !bridge_names.iter().any(|name| name == hidden),
            "L4 readonly bridge must hide mutation `{hidden}`: {bridge_names:?}"
        );
    }
    for kept in [
        "read",
        "glob",
        "grep",
        "code_intel",
        "shell",
        "job",
        "subagent",
    ] {
        assert!(
            bridge_names.iter().any(|name| name == kept),
            "L4 readonly bridge must keep core tool `{kept}`: {bridge_names:?}"
        );
    }
}
