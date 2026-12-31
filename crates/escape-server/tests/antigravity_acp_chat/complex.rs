use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, CatalogCell, LlmClient, SharedLlmClient};
use escape_runtime::{Runtime, RuntimeConfig};
use escape_server::data::antigravity_acp::AntigravityAcpTurnHook;
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::Store;
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

use crate::scripts::complex_script;
use crate::support::RejectHttpModel;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn complex_l4_acp_enforces_orchestration_only_resets_on_flag_change_and_bridges_mcp() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    std::fs::write(repo.join("Cargo.toml"), "[package]\nname=\"demo\"\n").expect("cargo");

    let acp_log = tmp.path().join("acp-policy-log.jsonl");
    let fake_bin = tmp.path().join("fake-complex-agy");
    let script = complex_script(&acp_log);
    std::fs::write(&fake_bin, script).expect("write fake complex agy");
    let mut perms = std::fs::metadata(&fake_bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&fake_bin, perms).expect("chmod");

    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(fake_bin);
    cfg.mcp_bridge_exe = Some(repo.join("opencode-dummy"));
    cfg.user_home = Some(tmp.path().to_path_buf());
    let acp = Arc::new(AntigravityAcpManager::new(cfg));
    acp.set_mcp_bridge(escape_antigravity::acp::AcpMcpBridgeTarget {
        bridge_file: Some(tmp.path().join("bridge.json")),
        server_url: Some("http://127.0.0.1:8788".to_owned()),
        bearer_token: Some("tok_test".to_owned()),
    });
    std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
    std::fs::write(&acp.profile().token_path, "{}").expect("token");

    let store = Arc::new(
        Store::open(&tmp.path().join("db.sqlite"))
            .await
            .expect("db"),
    );
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&repo)
                .with_env(
                    "ESCAPE_CONFIG",
                    repo.join("missing.json").display().to_string(),
                )
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config"),
    );
    let mut catalog = Catalog::from_snapshot("{}").expect("empty catalog");
    acp.overlay_catalog(&mut catalog);
    let catalog = Arc::new(catalog);
    let catalog_cell = Arc::new(CatalogCell::from_arc(Arc::clone(&catalog)));

    let info = ServerInfo {
        version: "test".to_owned(),
        pid: 1,
        hostname: None,
        urls: vec![],
        paths: ServerPaths {
            tmp: tmp.path().display().to_string(),
        },
        capabilities: None,
    };
    let base_state = AppState::new(info, Some("secret-pass".to_owned()), repo.clone())
        .with_store(Arc::clone(&store))
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog))
        .with_antigravity_acp(Arc::clone(&acp));
    let bridge_token = base_state.mcp_bridge_token().to_owned();

    let broker = Arc::new(PermissionBroker::from_state(&base_state));
    let sink = Arc::new(BusSink::from_state(&base_state));
    let runtime = Arc::new(
        Runtime::new_with_model_client(
            RuntimeConfig {
                store: Arc::clone(&store),
                config: Arc::clone(&config),
                catalog: catalog_cell,
                client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                tools: Arc::new(ToolRegistry::with_defaults()),
                sink,
                permissions: broker.clone(),
            },
            Arc::new(RejectHttpModel),
        )
        .with_harness_turn(Arc::new(AntigravityAcpTurnHook::new(Arc::clone(&acp)))),
    );
    runtime.start().await.expect("runtime start");
    let app = router(
        base_state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );

    let call_auth = |method: Method, path: String, body: Option<Value>, bearer: Option<String>| {
        let app = app.clone();
        async move {
            let mut builder = Request::builder().method(method).uri(path);
            if let Some(tok) = bearer {
                builder = builder.header("authorization", format!("Bearer {tok}"));
            } else {
                use base64::Engine as _;
                let encoded =
                    base64::engine::general_purpose::STANDARD.encode("escape:secret-pass");
                builder = builder.header("authorization", format!("Basic {encoded}"));
            }
            let req = match body {
                Some(json_body) => builder
                    .header(CONTENT_TYPE, "application/json")
                    .body(Body::from(serde_json::to_vec(&json_body).expect("json")))
                    .expect("req"),
                None => builder.body(Body::empty()).expect("req"),
            };
            let resp = app.oneshot(req).await.expect("oneshot");
            let status = resp.status();
            let bytes = to_bytes(resp.into_body(), 1024 * 1024)
                .await
                .expect("bytes");
            let parsed = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            };
            (status, parsed)
        }
    };

    // Bearer bridge token cannot access normal /api/session routes, only /api/experimental/mcp/*.
    let (st, _) = call_auth(
        Method::GET,
        "/api/session".to_owned(),
        None,
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::UNAUTHORIZED);

    // Create a Basic-mode ACP session with agent="heavy".
    let (st, ses) = call_auth(
        Method::POST,
        "/api/session".to_owned(),
        Some(json!({ "agent": "heavy" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{ses:?}");
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();

    let (st, _) = call_auth(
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
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Hello in basic mode" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Toggle Complex L4 mid-session: verify default L4 resolves to pure orchestrator + foreman enabled,
    // then explicitly switch rootTools to "readonly" to exercise preserved core-read/shell ACP parity.
    let (st, put_l4) = call_auth(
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
    let (st, orch_tools) = call_auth(
        Method::GET,
        format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=true"),
        None,
        Some(bridge_token.clone()),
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

    let (st, denied_shell) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": true,
            "name": "shell",
            "arguments": { "command": "echo no" }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{denied_shell:?}");
    assert_eq!(denied_shell["data"]["isError"], true);
    assert_eq!(
        denied_shell["data"]["metadata"]["policy"]["reasonCode"],
        "complex_orchestrator_tool_denied"
    );

    let (st, denied_job_queue) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": true,
            "name": "job",
            "arguments": { "action": "queue", "command": "echo no" }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{denied_job_queue:?}");
    assert_eq!(denied_job_queue["data"]["isError"], true);
    assert_eq!(
        denied_job_queue["data"]["metadata"]["policy"]["reasonCode"],
        "complex_orchestrator_tool_denied"
    );

    let (st, allowed_job_status) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": true,
            "name": "job",
            "arguments": { "action": "status" }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{allowed_job_status:?}");
    let status_out = allowed_job_status["data"]["output"].as_str().unwrap_or("");
    assert!(
        !status_out.contains("complex_orchestrator_tool_denied")
            && allowed_job_status["data"].get("metadata").is_none(),
        "job status must pass orchestrator PDP even when job service is unattached: {allowed_job_status:?}"
    );

    let (st, put_flags) = call_auth(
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
    let (st, mcp_tools) = call_auth(
        Method::GET,
        format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=false"),
        None,
        Some(bridge_token.clone()),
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
    let (st, mcp_core_tools) = call_auth(
        Method::GET,
        format!("/api/experimental/mcp/tools?sessionID={sid}&directTools=true"),
        None,
        Some(bridge_token.clone()),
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

    let (st, shell_call) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": true,
            "name": "shell",
            "arguments": { "command": "echo core-shell-ok" }
        })),
        Some(bridge_token.clone()),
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

    let (st, write_call) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": true,
            "name": "write",
            "arguments": { "path": "blocked-write.txt", "content": "no" }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{write_call:?}");
    assert_eq!(write_call["data"]["isError"], true, "{write_call:?}");
    assert!(
        write_call["data"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("complex_side_effect_denied")
            && write_call["data"]["output"]
                .as_str()
                .unwrap_or("")
                .contains("organizer"),
        "{write_call:?}"
    );
    assert_eq!(
        write_call["data"]["metadata"]["policy"]["reasonCode"],
        "complex_side_effect_denied"
    );
    assert_eq!(
        write_call["data"]["metadata"]["policy"]["alternative"]["agent"],
        "organizer"
    );
    assert!(
        !repo.join("blocked-write.txt").exists(),
        "denied L4 MCP write must not create a file"
    );

    // Bridge key_health receives live KeyHealthSource (surfaces antigravity-acp profile).
    let (st, kh_call) = call_auth(
        Method::POST,
        "/api/experimental/mcp/tools/call".to_owned(),
        Some(json!({
            "sessionID": sid,
            "directTools": false,
            "name": "key_health",
            "arguments": { "include_models": false }
        })),
        Some(bridge_token.clone()),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{kh_call:?}");
    assert_eq!(kh_call["data"]["isError"], false, "{kh_call:?}");
    assert!(
        kh_call["data"]["output"]
            .as_str()
            .unwrap_or("")
            .contains("antigravity-acp"),
        "{kh_call:?}"
    );

    // Turn 2 (Complex L4) -> must reset ACP session to sess_complex_2, include Complex L4 instructions,
    // use escape-agent-orchestrator MCP with --no-direct-tools, deny fs/read_text_file & run_command,
    // allow MCP subagent, and unwrap proxied tool name!
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Fix candle tick volatility bug" })),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let (st, _) = call_auth(
        Method::POST,
        format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT);

    // Inspect recorded ACP log
    let log_text = std::fs::read_to_string(&acp_log).expect("read acp log");
    let events: Vec<Value> = log_text
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).expect("json line"))
        .collect();

    let new_sessions: Vec<&Value> = events
        .iter()
        .filter(|e| e["event"] == "session/new")
        .collect();
    assert_eq!(
        new_sessions.len(),
        2,
        "flag change from Basic to Complex L4 must reset ACP session cleanly: {events:?}"
    );

    // Wave 2: persistent `agy acp` child is launched with the generated custom agent,
    // and the isolated profile contains the expected agent markdown.
    let acp_argvs: Vec<Vec<&str>> = events
        .iter()
        .filter(|e| e["event"] == "argv")
        .filter_map(|e| e["argv"].as_array())
        .map(|argv| argv.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .filter(|argv| argv.contains(&"acp"))
        .collect();
    assert_eq!(
        acp_argvs.len(),
        1,
        "one persistent agy acp child expected: {acp_argvs:?}"
    );
    assert!(
        acp_argvs[0]
            .windows(2)
            .any(|pair| pair == ["--agent", "escape-agent-harness"]),
        "expected --agent escape-agent-harness in argv: {:?}",
        acp_argvs[0]
    );
    let profile = acp.profile();
    let agent_path = profile.custom_agent_path();
    assert_eq!(
        agent_path,
        profile
            .gemini_home
            .join("config")
            .join("agents")
            .join("escape-agent-harness.md")
    );
    let agent_md = std::fs::read_to_string(&agent_path).expect("generated custom agent markdown");
    assert!(
        agent_md.contains("excludeDefaultComponents: true"),
        "{agent_md}"
    );
    assert!(agent_md.contains("inheritMcp: true"), "{agent_md}");
    assert!(agent_md.contains("mainAgent: true"), "{agent_md}");
    assert!(
        agent_md.contains("\n# Escape Agent Harness\n"),
        "{agent_md}"
    );
    let sess1 = new_sessions[0];
    let sess2 = new_sessions[1];
    assert_eq!(sess1["params"]["mcpServers"][0]["name"], "escape-agent");
    assert_eq!(
        sess2["params"]["mcpServers"][0]["name"], "escape-agent",
        "Complex L4 with rootTools=readonly keeps core direct tools available (mutation restriction is enforced by hook/bridge)"
    );
    let sess2_args: Vec<&str> = sess2["params"]["mcpServers"][0]["args"]
        .as_array()
        .expect("args")
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(
        sess2_args.contains(&"--no-direct-tools"),
        "Wave 1 bridge-only mode must always pass --no-direct-tools when a bridge is attached: {sess2_args:?}"
    );
    assert!(sess2_args.contains(&"--session"), "{sess2_args:?}");
    assert!(sess2_args.contains(&sid.as_str()), "{sess2_args:?}");

    let sys2 = sess2["params"]["_meta"]["antigravity"]["systemPrompt"]["append"]
        .as_str()
        .expect("systemPrompt.append on sess_2");
    assert!(sys2.contains("Complex Level 4"), "{sys2}");
    assert!(sys2.contains("organizer"), "{sys2}");
    assert!(sys2.contains("escape-agent"), "{sys2}");
    assert!(sys2.contains("complex_side_effect_denied"), "{sys2}");
    assert!(sys2.contains("[Escape Agent Runtime Context]"), "{sys2}");
    assert!(sys2.contains("working directory:"), "{sys2}");
    assert!(sys2.contains("platform:"), "{sys2}");
    assert!(sys2.contains("date (UTC):"), "{sys2}");
    assert!(sys2.contains("available escape-agent tools:"), "{sys2}");
    assert!(sys2.contains("tool usage:"), "{sys2}");

    let prompt2 = events
        .iter()
        .find(|e| e["event"] == "session/prompt" && e["sid"] == "sess_complex_2")
        .expect("prompt 2")["prompt"]
        .as_str()
        .expect("prompt text");
    assert!(
        prompt2.contains("<conversation_history>") && prompt2.contains("Hello in basic mode"),
        "reset ACP session must keep prior conversation summary: {prompt2}"
    );

    // fs/read_text_file stays available on root Complex L4 turn (core read).
    let fs_resp = events
        .iter()
        .find(|e| e["event"] == "fs_read_resp")
        .expect("fs_read_resp");
    assert!(
        fs_resp["resp"].get("error").is_none(),
        "L4 ACP read must not be blocked as restricted: {fs_resp:?}"
    );
    let fs_text = fs_resp["resp"]["result"]["content"]
        .as_str()
        .or_else(|| fs_resp["resp"]["result"].as_str())
        .unwrap_or("");
    assert!(
        fs_text.contains("demo"),
        "L4 ACP read returns the real file contents: {fs_resp:?}"
    );

    // native run_command is a preserved core shell capability and auto-allowed.
    let cmd_perm = events
        .iter()
        .find(|e| e["event"] == "cmd_perm_resp")
        .expect("cmd_perm_resp");
    assert_eq!(
        cmd_perm["resp"]["result"]["outcome"]["optionId"], "allow_once",
        "{cmd_perm:?}"
    );

    // MCP subagent permission allowed cleanly
    let mcp_perm = events
        .iter()
        .find(|e| e["event"] == "mcp_perm_resp")
        .expect("mcp_perm_resp");
    assert_eq!(
        mcp_perm["resp"]["result"]["outcome"]["optionId"], "allow_once",
        "{mcp_perm:?}"
    );

    // Assistant transcript recorded unwrapped tool name "subagent" with organizer input
    let (st, msgs) = call_auth(
        Method::GET,
        format!("/api/session/{sid}/message?order=asc"),
        None,
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK);
    let last_assistant = msgs["data"]
        .as_array()
        .expect("msgs")
        .iter()
        .rfind(|m| m["type"] == "assistant")
        .expect("assistant");
    let subagent_part = last_assistant["content"]
        .as_array()
        .expect("parts")
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "tc_subagent_mcp")
        .expect("unwrapped subagent tool part");
    assert_eq!(subagent_part["name"], "subagent", "{subagent_part:?}");
    assert_eq!(
        subagent_part["state"]["input"]["agent"], "organizer",
        "{subagent_part:?}"
    );
    assert_eq!(
        subagent_part["native"]["source"], "mcp_bridge",
        "proxied MCP tool calls must be marked as bridged: {subagent_part:?}"
    );
    assert_eq!(
        subagent_part["native"]["server"],
        "escape-agent-orchestrator"
    );
    assert_eq!(subagent_part["native"]["tool"], "subagent");
    assert_eq!(
        subagent_part["state"]["metadata"]["proxiedMCP"]["server"], "escape-agent-orchestrator",
        "proxied MCP metadata must be preserved: {subagent_part:?}"
    );
    assert_eq!(
        subagent_part["state"]["metadata"]["proxiedMCP"]["tool"],
        "subagent"
    );

    acp.shutdown().await;
}
