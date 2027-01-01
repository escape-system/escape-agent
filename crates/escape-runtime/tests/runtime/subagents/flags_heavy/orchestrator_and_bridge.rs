
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn complex_l4_defaults_to_pure_orchestrator_with_readonly_job_only() {
    let harness = Harness::new(
        vec![
            named_tool_script("read", "call_orch_read", json!({"path": "demo.txt"})),
            named_tool_script("shell", "call_orch_shell", json!({"command": "echo nope"})),
            named_tool_script(
                "write",
                "call_orch_write",
                json!({"path": "nope.txt", "content": "x"}),
            ),
            named_tool_script(
                "job",
                "call_orch_job_queue",
                json!({"action": "queue", "command": "echo no"}),
            ),
            named_tool_script("job", "call_orch_job_status", json!({"action": "status"})),
            text_script("pure orchestrator finished"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    std::fs::write(harness.work.join("demo.txt"), "secret\n").unwrap();
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "heavy": { "enabled": true, "primary": true }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 default orchestrator flags");

    harness.prompt("coordinate classes cleanly").await;

    let reqs = harness.model.requests();
    let root_req = &reqs[0];
    let tools: Vec<&str> = root_req.tools.iter().map(|t| t.name.as_str()).collect();
    for blocked in [
        "write",
        "edit",
        "patch",
        "symbol_edit",
        "read",
        "glob",
        "grep",
        "code_intel",
        "shell",
    ] {
        assert!(
            !tools.contains(&blocked),
            "L4 pure orchestrator must strip `{blocked}`: {tools:?}"
        );
    }
    for kept in ["subagent", "roster", "talk", "box_write", "box_read", "job"] {
        assert!(
            tools.contains(&kept),
            "L4 pure orchestrator must keep `{kept}`: {tools:?}"
        );
    }
    let sys = root_req.system.join("\n");
    assert!(
        sys.contains("[Pure Orchestrator Root")
            && sys.contains(
                "SEPARATE fresh `subagent(agent=\"organizer\", ...)` per distinct class/phase"
            )
            && sys.contains("Multiple `foreman` conveyor supervisors are allowed")
            && !sys.contains("[Heavy Mode Active"),
        "L4 pure orchestrator prompt mismatch: {sys}"
    );
    let read_res = request_tool_result(&reqs[1], 0);
    assert!(
        read_res.contains("complex_orchestrator_tool_denied"),
        "{read_res}"
    );
    let shell_res = request_tool_result(&reqs[2], 1);
    assert!(
        shell_res.contains("complex_orchestrator_tool_denied"),
        "{shell_res}"
    );
    let write_res = request_tool_result(&reqs[3], 2);
    assert!(
        write_res.contains("complex_side_effect_denied"),
        "{write_res}"
    );
    let job_queue_res = request_tool_result(&reqs[4], 3);
    assert!(
        job_queue_res.contains("complex_orchestrator_tool_denied"),
        "{job_queue_res}"
    );
    let job_status_res = request_tool_result(&reqs[5], 4);
    assert!(
        !job_status_res.contains("complex_orchestrator_tool_denied")
            && !job_status_res.contains("ComplexModePolicyError"),
        "read-only job status must stay allowed in orchestrator mode: {job_status_res}"
    );
    assert!(!harness.work.join("nope.txt").exists());
}

#[tokio::test]
async fn orchestrator_denies_all_mutating_job_actions_and_allows_status_list_wait() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": {
                        "complex": { "enabled": true, "level": 4 },
                        "foreman": { "enabled": false }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 orchestrator with foreman off");

    for action in [
        "queue", "schedule", "hold", "release", "merge", "split", "order", "cancel", "restart",
        "notify", "deploy",
    ] {
        let err = harness
            .runtime
            .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": action}))
            .await
            .expect("bridge result")
            .expect_err("mutating job action must be denied in orchestrator mode");
        assert!(
            err.message.contains("complex_orchestrator_tool_denied"),
            "action {action}: {}",
            err.message
        );
    }

    for action in ["status", "list"] {
        let res = harness
            .runtime
            .mcp_bridge_call_tool(&harness.session, true, "job", json!({"action": action}))
            .await
            .expect("bridge result");
        if let Err(err) = res {
            assert!(
                !err.message.contains("complex_orchestrator_tool_denied"),
                "read-only job action `{action}` must not be blocked: {}",
                err.message
            );
        }
    }

    // Even when `include_direct_tools` is false (real ACP `--no-direct-tools` bridge),
    // pure Orchestrator root must still expose `job` for read-only status/list/wait.
    let defs = harness
        .runtime
        .mcp_bridge_tool_definitions(&harness.session, false)
        .await
        .expect("bridge defs");
    assert!(
        defs.iter().any(|d| d.name == "job"),
        "Orchestrator ACP bridge must expose read-only `job`: {:?}",
        defs.iter().map(|d| &d.name).collect::<Vec<_>>()
    );
    let list_res = harness
        .runtime
        .mcp_bridge_call_tool(&harness.session, false, "job", json!({"action": "LIST"}))
        .await
        .expect("bridge result");
    if let Err(err) = list_res {
        assert!(
            !err.message.contains("not enabled")
                && !err.message.contains("complex_orchestrator_tool_denied")
                && !err.message.contains("unknown job action"),
            "case-insensitive read-only job action must pass bridge & tool dispatch: {}",
            err.message
        );
    }
}

#[tokio::test]
async fn full_root_tools_override_and_disabled_foreman_prompt_behavior() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_full_write",
                json!({"path": "override-ok.txt", "content": "allowed"}),
            ),
            text_script("full override done"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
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
                        "complex": { "enabled": true, "level": 4 },
                        "rootTools": "full",
                        "foreman": { "enabled": false }
                    }
                })),
                ..Default::default()
            },
        )
        .await
        .expect("patch L4 with rootTools=full and foreman=false");

    harness.prompt("write directly under full override").await;
    let reqs = harness.model.requests();
    let names: Vec<&str> = reqs[0].tools.iter().map(|t| t.name.as_str()).collect();
    assert!(
        names.contains(&"write"),
        "rootTools=full must keep write: {names:?}"
    );
    let sys = reqs[0].system.join("\n");
    assert!(
        sys.contains("`foreman` is disabled via flags")
            && sys.contains("open a fresh `organizer` per distinct class/phase"),
        "prompt must reflect foreman disabled and per-class organizer: {sys}"
    );
    assert_eq!(
        std::fs::read_to_string(harness.work.join("override-ok.txt")).unwrap(),
        "allowed"
    );
}

#[tokio::test]
async fn mcp_bridge_background_subagent_records_tool_call_id_and_settles() {
    let harness = Harness::new(
        vec![text_script("child finished")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;

    let res = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            false,
            "subagent",
            json!({
                "agent": "general",
                "description": "bridge wait check",
                "prompt": "say done",
                "background": true
            }),
        )
        .await
        .expect("bridge call")
        .expect("subagent ok");
    let meta = res.metadata.expect("subagent metadata");
    let wait_id = meta["waitID"].as_str().expect("waitID");

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        if harness.runtime.waits_snapshot(&harness.session).is_empty() {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "background subagent wait stayed active after child finished: {:?}",
            harness.runtime.waits_snapshot(&harness.session)
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let events = harness.sink.data("session.wait.updated");
    let matching: Vec<_> = events
        .iter()
        .filter(|data| data["wait"]["id"].as_str() == Some(wait_id))
        .collect();
    assert!(
        !matching.is_empty(),
        "expected session.wait.updated events for {wait_id}"
    );
    for data in &matching {
        let tool_call_id = data["wait"]["toolCallID"]
            .as_str()
            .expect("toolCallID string");
        assert!(
            tool_call_id.starts_with("mcp_"),
            "expected scoped mcp_ toolCallID on wait event, got {tool_call_id:?}"
        );
    }
    assert!(
        matching
            .iter()
            .any(|data| data["wait"]["status"].as_str() == Some("completed")),
        "expected wait {wait_id} to settle completed: {matching:?}"
    );
}

async fn recorded_tool_names(harness: &Harness) -> Vec<String> {
    let msgs = super::session_messages(&harness.store, &harness.session).await;
    msgs.iter()
        .flat_map(|m| m["content"].as_array().into_iter().flatten())
        .filter(|p| p["type"] == "tool")
        .filter_map(|p| p["name"].as_str().map(str::to_owned))
        .collect::<Vec<String>>()
}
