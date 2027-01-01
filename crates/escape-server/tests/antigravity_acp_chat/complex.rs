use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::complex_harness::ComplexHarness;
use crate::complex_verify::verify_l4_reset_and_mcp_bridge;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn complex_l4_acp_enforces_orchestration_only_resets_on_flag_change_and_bridges_mcp() {
    let harness = ComplexHarness::start().await;

    // Bearer bridge token cannot access normal /api/session routes, only /api/experimental/mcp/*.
    let (st, _) = harness
        .call_auth(
            Method::GET,
            "/api/session".to_owned(),
            None,
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Create a Basic-mode ACP session with agent="heavy".
    let (st, ses) = harness
        .call_auth(
            Method::POST,
            "/api/session".to_owned(),
            Some(json!({ "agent": "heavy" })),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{ses:?}");
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();

    let (st, _) = harness
        .call_auth(
            Method::POST,
            format!("/api/session/{sid}/model"),
            Some(json!({
                "model": { "providerID": "antigravity-acp", "id": "gemini-4-hydrogen", "variant": "xhigh" }
            })),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Turn 1 (Basic mode) -> creates sess_complex_1 with escape-agent MCP (not orchestrator-only).
    let (st, _) = harness
        .call_auth(
            Method::POST,
            format!("/api/session/{sid}/prompt"),
            Some(json!({ "text": "Hello in basic mode" })),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = harness
        .call_auth(
            Method::POST,
            format!("/api/experimental/session/{sid}/wait?timeout=10"),
            None,
            None,
        )
        .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Toggle Complex L4 mid-session: verify default L4 resolves to pure orchestrator + foreman enabled,
    // then explicitly switch rootTools to "readonly" to exercise preserved core-read/shell ACP parity.
    let (st, put_l4) = harness
        .call_auth(
            Method::PUT,
            format!("/api/session/{sid}/flags"),
            Some(json!({
                "complex": { "enabled": true, "level": 4 },
                "heavy": { "enabled": true, "primary": true }
            })),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{put_l4:?}");
    assert_eq!(put_l4["data"]["effective"]["rootTools"], "orchestrator");
    assert_eq!(put_l4["data"]["effective"]["rootToolsSource"], "auto");
    assert_eq!(put_l4["data"]["effective"]["restrictsRootTools"], true);
    assert_eq!(put_l4["data"]["effective"]["restrictsAllDirectTools"], true);
    assert_eq!(put_l4["data"]["effective"]["foremanEnabled"], true);
    assert_eq!(put_l4["data"]["effective"]["foremanSource"], "auto");
    assert_eq!(put_l4["data"]["effective"]["heavyPrimaryEffective"], false);
    assert_eq!(put_l4["data"]["effective"]["organizerAllowed"], true);

    // Confirm pure orchestrator hides shell/lane and keeps read-only job + orchestration on MCP bridge.
    let (st, orch_tools) = harness
        .call_auth(
            Method::GET,
            format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=true"),
            None,
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{orch_tools:?}");
    let orch_names: Vec<&str> = orch_tools["data"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(!orch_names.contains(&"shell"), "{orch_names:?}");
    assert!(!orch_names.contains(&"lane"), "{orch_names:?}");
    assert!(orch_names.contains(&"job"), "{orch_names:?}");
    assert!(orch_names.contains(&"subagent"), "{orch_names:?}");

    let (st, denied_shell) = harness
        .call_auth(
            Method::POST,
            "/api/experimental/mcp/tools/call".to_owned(),
            Some(json!({
                "sessionID": sid,
                "directTools": true,
                "name": "shell",
                "arguments": { "command": "echo no" }
            })),
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{denied_shell:?}");
    assert_eq!(denied_shell["data"]["isError"], true);
    assert_eq!(
        denied_shell["data"]["metadata"]["policy"]["reasonCode"],
        "complex_orchestrator_tool_denied"
    );

    let (st, denied_job_queue) = harness
        .call_auth(
            Method::POST,
            "/api/experimental/mcp/tools/call".to_owned(),
            Some(json!({
                "sessionID": sid,
                "directTools": true,
                "name": "job",
                "arguments": { "action": "queue", "command": "echo no" }
            })),
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{denied_job_queue:?}");
    assert_eq!(denied_job_queue["data"]["isError"], true);
    assert_eq!(
        denied_job_queue["data"]["metadata"]["policy"]["reasonCode"],
        "complex_orchestrator_tool_denied"
    );

    let (st, allowed_job_status) = harness
        .call_auth(
            Method::POST,
            "/api/experimental/mcp/tools/call".to_owned(),
            Some(json!({
                "sessionID": sid,
                "directTools": true,
                "name": "job",
                "arguments": { "action": "status" }
            })),
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{allowed_job_status:?}");
    let status_out = allowed_job_status["data"]["output"].as_str().unwrap_or("");
    assert!(
        !status_out.contains("complex_orchestrator_tool_denied")
            && allowed_job_status["data"].get("metadata").is_none(),
        "job status must pass orchestrator PDP even when job service is unattached: {allowed_job_status:?}"
    );

    let (st, put_flags) = harness
        .call_auth(
            Method::PUT,
            format!("/api/session/{sid}/flags"),
            Some(json!({
                "rootTools": "readonly"
            })),
            None,
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{put_flags:?}");
    assert_eq!(put_flags["data"]["effective"]["rootTools"], "readonly");
    assert_eq!(put_flags["data"]["effective"]["rootToolsSource"], "manual");
    assert_eq!(put_flags["data"]["effective"]["restrictsRootTools"], true);
    assert_eq!(
        put_flags["data"]["effective"]["restrictsAllDirectTools"],
        false
    );
    assert_eq!(
        put_flags["data"]["effective"]["heavyPrimaryEffective"],
        true
    );

    // Verify /api/experimental/mcp/tools with bearer bridge token under Complex L4:
    let (st, mcp_tools) = harness
        .call_auth(
            Method::GET,
            format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=false"),
            None,
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{mcp_tools:?}");
    let names: Vec<&str> = mcp_tools["data"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(names.contains(&"subagent"), "missing subagent: {names:?}");
    assert!(names.contains(&"roster"), "missing roster: {names:?}");
    assert!(
        names.contains(&"key_health"),
        "missing key_health: {names:?}"
    );
    assert!(
        !names.contains(&"shell"),
        "shell must be hidden when directTools=false: {names:?}"
    );
    assert!(
        !names.contains(&"read"),
        "read must be hidden when directTools=false: {names:?}"
    );
    assert!(
        !names.contains(&"lane"),
        "lane must be hidden when directTools=false: {names:?}"
    );

    // P0-5 parity: with direct tools enabled at Complex L4 root, core tools
    // (shell/job/direct orchestration) remain exposed while side-effecting
    // mutation tools are denied structurally.
    let (st, mcp_core_tools) = harness
        .call_auth(
            Method::GET,
            format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=true"),
            None,
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{mcp_core_tools:?}");
    let core_names: Vec<&str> = mcp_core_tools["data"]["tools"]
        .as_array()
        .expect("tools")
        .iter()
        .filter_map(|t| t["name"].as_str())
        .collect();
    assert!(
        core_names.contains(&"shell"),
        "L4 direct tools keep shell: {core_names:?}"
    );
    assert!(
        core_names.contains(&"job"),
        "L4 direct tools keep job: {core_names:?}"
    );
    assert!(
        core_names.contains(&"subagent"),
        "L4 direct tools keep orchestration: {core_names:?}"
    );

    let (st, shell_call) = harness
        .call_auth(
            Method::POST,
            "/api/experimental/mcp/tools/call".to_owned(),
            Some(json!({
                "sessionID": sid,
                "directTools": true,
                "name": "shell",
                "arguments": { "command": "echo core-shell-ok" }
            })),
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{shell_call:?}");
    assert_eq!(
        shell_call["data"]["isError"], false,
        "L4 bridge shell is a preserved core capability: {shell_call:?}"
    );
    assert!(
        shell_call["data"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("core-shell-ok"),
        "{shell_call:?}"
    );

    let (st, write_call) = harness
        .call_auth(
            Method::POST,
            "/api/experimental/mcp/tools/call".to_owned(),
            Some(json!({
                "sessionID": sid,
                "directTools": true,
                "name": "write",
                "arguments": { "path": "blocked-write.txt", "content": "no" }
            })),
            Some(harness.bridge_token.clone()),
        )
        .await;
    assert_eq!(st, StatusCode::OK, "{write_call:?}");
    assert_eq!(write_call["data"]["isError"], true, "{write_call:?}");
    verify_l4_reset_and_mcp_bridge(&harness, &sid, &write_call).await;
}
