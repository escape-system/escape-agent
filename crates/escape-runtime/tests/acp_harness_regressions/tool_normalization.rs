
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn harness_tool_calls_are_normalized_to_canonical_opencode_contracts() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let hook = Arc::new(RecordingHook::new(
        "claude-acp",
        "Claude ACP",
        vec![
            // 1) Vendor shell tool with exitCode in completion metadata and omitted name on update.
            HarnessStreamEvent::ToolCallStart {
                id: "tc_shell_1".to_owned(),
                name: "run_command".to_owned(),
                input: json!({
                    "CommandLine": "cargo test",
                    "toolSummary": "Run tests",
                    "Cwd": "/repo"
                }),
                native: Some(json!({"source": "acp", "tool": "run_command"})),
            },
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_shell_1".to_owned(),
                status: HarnessToolStatus::Completed,
                name: None,
                input: None,
                output: Some("1 failed".to_owned()),
                error: None,
                metadata: Some(json!({"exitCode": 1})),
                native: Some(json!({"source": "acp", "tool": "run_command"})),
            },
            // 2) Vendor shell tool with exit_code inside JSON output and omitted name/native on update.
            HarnessStreamEvent::ToolCallStart {
                id: "tc_shell_2".to_owned(),
                name: "run_command".to_owned(),
                input: json!({"CommandLine": "cargo check"}),
                native: Some(json!({"source": "acp", "tool": "run_command"})),
            },
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_shell_2".to_owned(),
                status: HarnessToolStatus::Completed,
                name: None,
                input: None,
                output: Some(r#"{"exit_code": 2, "stdout": "compile error"}"#.to_owned()),
                error: None,
                metadata: None,
                native: None,
            },
            // 3) Vendor read tool with AbsolutePath/StartLine/EndLine and no caller native map.
            HarnessStreamEvent::ToolCallStart {
                id: "tc_read".to_owned(),
                name: "view_file".to_owned(),
                input: json!({
                    "AbsolutePath": "/repo/src/lib.rs",
                    "StartLine": 10,
                    "EndLine": 25
                }),
                native: None,
            },
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_read".to_owned(),
                status: HarnessToolStatus::Completed,
                name: None,
                input: None,
                output: Some("pub fn lib() {}".to_owned()),
                error: None,
                metadata: None,
                native: None,
            },
            // 4) Vendor edit tool with native lacking "tool".
            HarnessStreamEvent::ToolCallStart {
                id: "tc_edit".to_owned(),
                name: "replace_file_content".to_owned(),
                input: json!({
                    "TargetFile": "/repo/a.rs",
                    "TargetContent": "old",
                    "ReplacementContent": "new"
                }),
                native: Some(json!({"source": "acp"})),
            },
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_edit".to_owned(),
                status: HarnessToolStatus::Completed,
                name: Some("replace_file_content".to_owned()),
                input: None,
                output: Some("updated".to_owned()),
                error: None,
                metadata: None,
                native: Some(json!({"source": "acp"})),
            },
            // 5) Vendor write tool emitted directly via ToolCallUpdate (no prior ToolCallStart).
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_write".to_owned(),
                status: HarnessToolStatus::Completed,
                name: Some("write_to_file".to_owned()),
                input: Some(json!({
                    "TargetFile": "/repo/b.rs",
                    "CodeContent": "fn main() {}"
                })),
                output: Some("written".to_owned()),
                error: None,
                metadata: None,
                native: None,
            },
            // 6) Unnamed tool inferred from metadata.title on first ToolCallUpdate.
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_title_read".to_owned(),
                status: HarnessToolStatus::Completed,
                name: None,
                input: Some(json!({"AbsolutePath": "/repo/Cargo.toml"})),
                output: Some("[package]".to_owned()),
                error: None,
                metadata: Some(json!({"title": "Read file Cargo.toml"})),
                native: None,
            },
            // 7) Unknown custom MCP tool stays untouched verbatim.
            HarnessStreamEvent::ToolCallStart {
                id: "tc_custom".to_owned(),
                name: "my_custom_mcp".to_owned(),
                input: json!({"customKey": "customVal"}),
                native: None,
            },
            HarnessStreamEvent::ToolCallUpdate {
                id: "tc_custom".to_owned(),
                status: HarnessToolStatus::Completed,
                name: None,
                input: None,
                output: Some("done".to_owned()),
                error: None,
                metadata: Some(json!({"title": "Read docs for custom tool"})),
                native: None,
            },
            HarnessStreamEvent::TextDelta("done".to_owned()),
            HarnessStreamEvent::TextEnd(String::new()),
        ],
        10,
        0.01,
    ));

    let runtime = harness.restart();
    runtime.set_harness_turn_hook(Arc::clone(&hook) as _);
    runtime.start().await.expect("start");

    harness
        .store
        .patch_session(
            &harness.session,
            SessionPatch {
                model: Some(json!({"providerID": "claude-acp", "id": "sonnet-4"})),
                ..SessionPatch::default()
            },
        )
        .await
        .expect("patch claude");
    harness.enqueue("normalize tools").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let messages = harness.messages().await;
    let assistant = messages
        .iter()
        .find(|m| m["type"] == "assistant")
        .expect("assistant message");
    let parts = assistant["content"].as_array().expect("assistant content");
    let tool_part = |id: &str| -> &Value {
        parts
            .iter()
            .find(|p| p["type"] == "tool" && p["id"] == id)
            .unwrap_or_else(|| panic!("missing tool part {id}: {parts:#?}"))
    };

    let shell1 = tool_part("tc_shell_1");
    assert_eq!(shell1["name"], "shell");
    assert_eq!(shell1["state"]["input"]["command"], "cargo test");
    assert_eq!(shell1["state"]["input"]["description"], "Run tests");
    assert_eq!(shell1["state"]["input"]["workdir"], "/repo");
    assert_eq!(shell1["state"]["metadata"]["exit"], 1);
    assert_eq!(shell1["native"]["source"], "acp");
    assert_eq!(shell1["native"]["tool"], "run_command");
    assert_eq!(shell1["native"]["rawTool"], "run_command");

    let shell2 = tool_part("tc_shell_2");
    assert_eq!(shell2["name"], "shell");
    assert_eq!(shell2["state"]["input"]["command"], "cargo check");
    assert_eq!(shell2["state"]["metadata"]["exit"], 2);
    assert_eq!(shell2["native"]["source"], "acp");
    assert_eq!(shell2["native"]["tool"], "run_command");
    assert_eq!(shell2["native"]["rawTool"], "run_command");

    let read = tool_part("tc_read");
    assert_eq!(read["name"], "read");
    assert_eq!(read["state"]["input"]["path"], "/repo/src/lib.rs");
    assert_eq!(read["state"]["input"]["offset"], 10);
    assert_eq!(read["state"]["input"]["limit"], 16);
    assert_eq!(read["native"]["tool"], "view_file");
    assert_eq!(read["native"]["rawTool"], "view_file");

    let edit = tool_part("tc_edit");
    assert_eq!(edit["name"], "edit");
    assert_eq!(edit["state"]["input"]["path"], "/repo/a.rs");
    assert_eq!(edit["state"]["input"]["oldString"], "old");
    assert_eq!(edit["state"]["input"]["newString"], "new");
    assert_eq!(edit["native"]["source"], "acp");
    assert_eq!(edit["native"]["tool"], "replace_file_content");
    assert_eq!(edit["native"]["rawTool"], "replace_file_content");

    let write = tool_part("tc_write");
    assert_eq!(write["name"], "write");
    assert_eq!(write["state"]["input"]["path"], "/repo/b.rs");
    assert_eq!(write["state"]["input"]["content"], "fn main() {}");
    assert_eq!(write["native"]["tool"], "write_to_file");
    assert_eq!(write["native"]["rawTool"], "write_to_file");

    let title_read = tool_part("tc_title_read");
    assert_eq!(title_read["name"], "read");
    assert_eq!(title_read["state"]["input"]["path"], "/repo/Cargo.toml");

    let custom = tool_part("tc_custom");
    assert_eq!(custom["name"], "my_custom_mcp");
    assert_eq!(custom["state"]["input"], json!({"customKey": "customVal"}));
    assert!(
        custom.get("native").is_none(),
        "unexpected native: {custom:#?}"
    );

    // Verify emitted SSE events carry canonical names, inputs, metadata.exit, and rawTool.
    let started = harness.sink.data("session.tool.input.started");
    let started_by_id = |id: &str| -> &Value {
        started
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("missing input.started for {id}: {started:#?}"))
    };
    assert_eq!(started_by_id("tc_shell_1")["name"], "shell");
    assert_eq!(started_by_id("tc_shell_2")["name"], "shell");
    assert_eq!(started_by_id("tc_read")["name"], "read");
    assert_eq!(started_by_id("tc_edit")["name"], "edit");
    assert_eq!(started_by_id("tc_write")["name"], "write");
    assert_eq!(started_by_id("tc_title_read")["name"], "read");
    assert_eq!(started_by_id("tc_custom")["name"], "my_custom_mcp");

    let called = harness.sink.data("session.tool.called");
    let called_by_id = |id: &str| -> &Value {
        called
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("missing tool.called for {id}: {called:#?}"))
    };
    assert_eq!(called_by_id("tc_shell_1")["input"]["command"], "cargo test");
    assert_eq!(
        called_by_id("tc_shell_1")["native"]["rawTool"],
        "run_command"
    );
    assert_eq!(called_by_id("tc_read")["input"]["path"], "/repo/src/lib.rs");
    assert_eq!(called_by_id("tc_read")["input"]["offset"], 10);
    assert_eq!(called_by_id("tc_read")["input"]["limit"], 16);
    assert_eq!(called_by_id("tc_read")["native"]["rawTool"], "view_file");
    assert_eq!(called_by_id("tc_edit")["input"]["oldString"], "old");
    assert_eq!(called_by_id("tc_edit")["input"]["newString"], "new");
    assert_eq!(
        called_by_id("tc_edit")["native"]["rawTool"],
        "replace_file_content"
    );
    assert_eq!(called_by_id("tc_write")["input"]["content"], "fn main() {}");
    assert_eq!(
        called_by_id("tc_write")["native"]["rawTool"],
        "write_to_file"
    );
    assert_eq!(
        called_by_id("tc_custom")["input"],
        json!({"customKey": "customVal"})
    );
    assert!(called_by_id("tc_custom").get("native").is_none());

    let succeeded = harness.sink.data("session.tool.success");
    let success_by_id = |id: &str| -> &Value {
        succeeded
            .iter()
            .find(|e| e["id"] == id)
            .unwrap_or_else(|| panic!("missing tool.success for {id}: {succeeded:#?}"))
    };
    assert_eq!(success_by_id("tc_shell_1")["metadata"]["exit"], 1);
    assert_eq!(
        success_by_id("tc_shell_1")["native"]["rawTool"],
        "run_command"
    );
    assert_eq!(success_by_id("tc_shell_2")["metadata"]["exit"], 2);
    assert_eq!(
        success_by_id("tc_shell_2")["native"]["rawTool"],
        "run_command"
    );
    assert!(success_by_id("tc_custom").get("native").is_none());
}
