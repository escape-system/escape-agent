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
