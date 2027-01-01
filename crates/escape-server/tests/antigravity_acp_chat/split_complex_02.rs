#[allow(clippy::too_many_lines)]
async fn complex_l4_rest(
    repo: std::path::PathBuf,
    acp: Arc<AntigravityAcpManager>,
    acp_log: std::path::PathBuf,
    bridge_token: String,
    sid: String,
    write_call: Value,
    app: axum::Router,
) {
    let call_auth = |method: Method, path: String, body: Option<Value>, bearer: Option<String>| {
        let app = app.clone();
        async move {
            let mut builder = Request::builder().method(method).uri(path);
            if let Some(tok) = bearer {
                builder = builder.header("authorization", format!("Bearer {tok}"));
            } else {
                use base64::Engine as _;
                let encoded = base64::engine::general_purpose::STANDARD.encode("escape:secret-pass");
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
            let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.expect("bytes");
            let parsed = if bytes.is_empty() {
                Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap_or(Value::Null)
            };
            (status, parsed)
        }
    };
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
