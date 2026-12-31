//! Tool execution, permission policy, expectation stripping, and malformed
//! argument handling.

use std::sync::Arc;

use escape_llm::{LlmEvent, Role};
use serde_json::{Value, json};

use crate::support::*;

#[tokio::test]
async fn tool_call_runs_then_second_step_answers() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("the file says hello"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("read the file").await;

    assert!(
        harness.sink.has("session.tool.called"),
        "expected session.tool.called, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert!(
        harness.sink.has("session.tool.success"),
        "expected session.tool.success, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 2);

    let requests = harness.model.requests();
    let second = &requests[1];
    let result = second
        .messages
        .iter()
        .find(|message| message.role == Role::Tool)
        .expect("tool result");
    let text = match &result.content[0] {
        escape_llm::ContentPart::ToolResult { content, .. } => content,
        other => panic!("unexpected part {other:?}"),
    };
    assert!(text.contains("hello world"), "got {text:?}");

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    assert_eq!(assistants.len(), 2);
    assert_eq!(assistants[0]["content"][1]["state"]["status"], "completed");
    assert_eq!(
        assistants[0]["content"][1]["state"]["input"]["path"],
        "hello.txt"
    );
}

#[tokio::test]
async fn tool_error_continues_to_a_final_answer() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_1",
                json!({"path": "missing.txt", "expectation": expectation()}),
            ),
            text_script("I could not read it"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("read missing").await;

    assert!(harness.sink.has("session.tool.failed"));
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert_eq!(harness.model.calls(), 2);
    let requests = harness.model.requests();
    let result = requests[1]
        .messages
        .iter()
        .find(|message| message.role == Role::Tool)
        .expect("tool result");
    match &result.content[0] {
        escape_llm::ContentPart::ToolResult { is_error, .. } => assert!(*is_error),
        other => panic!("unexpected part {other:?}"),
    }
}

#[tokio::test]
async fn permission_deny_becomes_a_tool_error() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("permission was denied"),
        ],
        Arc::new(DenyAll),
        json!({}),
        Some(json!([{"action": "read", "resource": "*", "effect": "ask"}])),
    )
    .await;
    harness.prompt("read anyway").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    let message = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(message.starts_with("no tools for you"), "{message}");
    assert!(
        message.contains("[reason_code=user_denied; Ask the user to allow"),
        "model-visible error carries reason code + remediation: {message}"
    );
    assert_eq!(failures[0]["executed"], false);
    assert_eq!(
        failures[0]["metadata"]["policy"]["reasonCode"],
        "user_denied"
    );
    assert_eq!(failures[0]["metadata"]["policy"]["source"], "user");
    assert_eq!(
        failures[0]["metadata"]["policy"]["alternative"]["kind"],
        "permission"
    );
    let denied = harness.sink.data("policy.denied");
    assert_eq!(
        denied.len(),
        1,
        "one durable policy.denied event per denial: {denied:?}"
    );
    assert_eq!(denied[0]["sessionID"], harness.session);
    assert_eq!(denied[0]["toolCallID"], "call_1");
    assert_eq!(denied[0]["tool"], "read");
    assert_eq!(denied[0]["action"], "read");
    assert_eq!(denied[0]["reasonCode"], "user_denied");
    assert_eq!(denied[0]["source"], "user");
    assert_eq!(denied[0]["alternative"]["kind"], "permission");
    assert!(denied[0]["assistantMessageID"].is_string());
    assert!(denied[0].get("missionID").is_none());
    assert!(!denied[0].to_string().contains("null"));
    let stored = harness
        .store
        .events_after(&harness.session, 0, 200)
        .await
        .expect("events");
    let stored_denial = stored
        .iter()
        .find(|event| event.kind == "policy.denied")
        .expect("durable policy.denied stored");
    assert_eq!(stored_denial.version, 1);
    assert_eq!(stored_denial.data["reasonCode"], "user_denied");
    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    let part = assistants[0]["content"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "call_1")
        .expect("tool part");
    assert_eq!(part["state"]["status"], "error");
    assert_eq!(
        part["state"]["metadata"]["policy"]["reasonCode"],
        "user_denied"
    );
    assert!(!harness.sink.has("session.tool.success"));
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
}

#[tokio::test]
async fn explore_denies_compound_shell_search_commands_while_allowing_git() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_explore_rg",
                json!({"command": "cd crates && rg -n missing_fn .", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_explore_git",
                json!({"command": "git --version", "expectation": expectation()}),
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
    assert_eq!(failures.len(), 1, "only compound `rg` fails: {failures:?}");
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
    let msg = failures[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        msg.contains("Use structured tools (`read`, `glob`, `grep`, `code_intel`")
            && msg.contains("no_ignore: true"),
        "expected helpful hint, got: {msg}"
    );
    let successes = harness.sink.data("session.tool.success");
    assert_eq!(
        successes.len(),
        1,
        "git shell command still succeeds: {successes:?}"
    );
}

// POSIX pipelines (`head`) and `;` chains evaluated by the real shell.
#[cfg(unix)]
#[tokio::test]
async fn explore_allows_piped_stream_shapers_after_git_while_blocking_file_args() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_explore_git_head",
                json!({"command": "git log --oneline -20; echo ---STATUS---; git status --short | head -n 100", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_explore_head_file",
                json!({"command": "git status | head -n 20 Cargo.toml", "expectation": expectation()}),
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

    harness.prompt("inspect git with head filter").await;

    let successes = harness.sink.data("session.tool.success");
    assert_eq!(
        successes.len(),
        1,
        "git piped through `head -n 100` succeeds: {successes:?}"
    );
    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(
        failures.len(),
        1,
        "piped `head` with file arg still denied: {failures:?}"
    );
    assert_eq!(failures[0]["error"]["type"], "PermissionDeniedError");
}

// POSIX heredoc/printf/grep corpus evaluated by the real shell.
#[cfg(unix)]
#[tokio::test]
async fn heavy_allows_heredoc_file_writes_and_grep_filters_but_not_file_reads() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_heavy_heredoc",
                json!({
                    "command": "cat > replay-check.txt <<'EOF'\nhello; ls /\nhead -n 3 secrets\nEOF\ntest -s replay-check.txt",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "shell",
                "call_heavy_grep_filter",
                json!({
                    "command": "printf 'KEY=1\\nA=2\\n' | grep -Ev 'KEY|SECRET' | head -5",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "shell",
                "call_heavy_cat_read",
                json!({"command": "cat replay-check.txt", "expectation": expectation()}),
            ),
            named_tool_script(
                "shell",
                "call_heavy_grep_recursive",
                json!({"command": "printf 'a\\n' | grep -r a", "expectation": expectation()}),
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
                agent: Some("heavy".to_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("patch heavy agent");

    harness.prompt("write a script then filter output").await;

    let successes = harness.sink.data("session.tool.success");
    assert_eq!(
        successes.len(),
        2,
        "heredoc write and grep stdin filter succeed: {successes:?}"
    );
    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(
        failures.len(),
        2,
        "file read via `cat` and recursive `grep` stay denied: {failures:?}"
    );
    for failure in &failures {
        assert_eq!(failure["error"]["type"], "PermissionDeniedError");
    }
}

#[tokio::test]
async fn expectation_is_injected_and_stripped() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("read").await;

    let requests = harness.model.requests();
    let schema = &requests[0]
        .tools
        .iter()
        .find(|tool| tool.name == "read")
        .expect("read")
        .input_schema;
    assert_eq!(
        schema["properties"]["expectation"]["required"],
        json!(["why", "expect_seconds", "intervene_after_seconds"])
    );
    let called = harness.sink.data("session.tool.called");
    assert!(called[0]["input"].get("expectation").is_none());

    let messages = harness.messages().await;
    let assistants = assistants(&messages);
    let input = &assistants[0]["content"][1]["state"]["input"];
    assert_eq!(input["path"], "hello.txt");
    assert!(input.get("expectation").is_none());
}

#[tokio::test]
async fn malformed_tool_arguments_become_a_tool_error_and_turn_recovers() {
    let harness = Harness::new(
        vec![
            Script::Events(vec![
                LlmEvent::StepStart,
                LlmEvent::ToolInputStart {
                    id: "call_bad_json".to_owned(),
                    name: "read".to_owned(),
                },
                LlmEvent::ToolInputEnd {
                    id: "call_bad_json".to_owned(),
                    text: "{\"path\": \"hello.txt\"".to_owned(),
                },
                LlmEvent::ToolCall {
                    id: "call_bad_json".to_owned(),
                    name: "read".to_owned(),
                    input: Value::String("{\"path\": \"hello.txt\"".to_owned()),
                },
                LlmEvent::Finish {
                    reason: "tool-calls".to_owned(),
                    usage: usage(),
                },
            ]),
            text_script("recovered after malformed tool json"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("read hello.txt").await;

    let failures = harness.sink.data("session.tool.failed");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["type"], "InvalidToolArgumentsError");
    assert_eq!(failures[0]["executed"], false);
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "expected session.execution.succeeded, calls={}, events={:?}",
        harness.model.calls(),
        harness.sink.kinds()
    );
    assert!(!harness.sink.has("session.execution.failed"));
}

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

#[tokio::test]
async fn mcp_bridge_write_records_mutation_ledger_once() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    std::fs::create_dir_all(harness.work.join("src")).expect("src dir");
    let result = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            true,
            "write",
            json!({"path": "src/lib.rs", "content": "pub fn bridged() -> u8 { 1 }\n"}),
        )
        .await
        .expect("bridge result")
        .expect("bridged write succeeds");
    assert!(
        result
            .output
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
            || result.content.is_some(),
        "bridged write must return tool output/content"
    );
    assert_eq!(
        std::fs::read_to_string(harness.work.join("src/lib.rs")).expect("written file"),
        "pub fn bridged() -> u8 { 1 }\n"
    );
    let mutations = harness.sink.data("mutation.recorded");
    assert_eq!(
        mutations.len(),
        1,
        "bridged write must record exactly one mutation.recorded event: {mutations:?}"
    );
    let mutation = &mutations[0];
    assert_eq!(mutation["tool"], "write");
    assert_eq!(mutation["action"], "fs.write");
    assert_eq!(mutation["sessionID"], harness.session);
    assert!(
        mutation["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == "src/lib.rs")),
        "mutation event must carry the written file: {mutation:?}"
    );
    assert!(
        mutation["toolCallID"]
            .as_str()
            .is_some_and(|id| id.starts_with("mcp_")),
        "mutation event must carry the bridged tool call id: {mutation:?}"
    );
}

#[tokio::test]
async fn mcp_bridge_ask_deny_emits_durable_policy_denied() {
    // Ask rule + denying permission handler: exactly one denial, durable
    // policy.denied event, no file written.
    let ask_harness = Harness::new(
        vec![],
        Arc::new(DenyAll),
        json!({"permissions": [{"action": "edit", "resource": "*", "effect": "ask"}]}),
        None,
    )
    .await;
    let err = ask_harness
        .runtime
        .mcp_bridge_call_tool(
            &ask_harness.session,
            true,
            "write",
            json!({"path": "ask-denied.txt", "content": "no"}),
        )
        .await
        .expect("bridge result")
        .expect_err("denied Ask must fail the tool call");
    assert!(
        err.metadata
            .as_ref()
            .is_some_and(|meta| meta["policy"]["reasonCode"] == "user_denied"),
        "expected user_denied policy metadata: {:?}",
        err.metadata
    );
    assert!(!ask_harness.work.join("ask-denied.txt").exists());
    let denied = ask_harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "expected one policy.denied: {denied:?}");
    assert_eq!(denied[0]["tool"], "write");
    assert_eq!(denied[0]["reasonCode"], "user_denied");
    assert_eq!(denied[0]["action"], "edit");

    // Static Deny rule: no permission prompt, durable policy.denied.
    let deny_harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"permissions": [{"action": "edit", "resource": "*", "effect": "deny"}]}),
        None,
    )
    .await;
    let err = deny_harness
        .runtime
        .mcp_bridge_call_tool(
            &deny_harness.session,
            true,
            "write",
            json!({"path": "rule-denied.txt", "content": "no"}),
        )
        .await
        .expect("bridge result")
        .expect_err("deny rule must fail the tool call");
    assert!(
        err.metadata
            .as_ref()
            .is_some_and(|meta| meta["policy"]["reasonCode"] == "permission_rule_denied"),
        "expected permission_rule_denied policy metadata: {:?}",
        err.metadata
    );
    assert!(!deny_harness.work.join("rule-denied.txt").exists());
    let denied = deny_harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "expected one policy.denied: {denied:?}");
    assert_eq!(denied[0]["tool"], "write");
    assert_eq!(denied[0]["reasonCode"], "permission_rule_denied");
}
