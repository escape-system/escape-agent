use serde_json::{Value, json};
use tokio::io::{AsyncWriteExt, BufReader};

pub(super) fn default_config_options() -> Value {
    json!([
        {
            "id": "model",
            "name": "Model",
            "category": "model",
            "type": "select",
            "currentValue": "gemini-2.5-pro",
            "options": [
                {"value": "gemini-2.5-pro", "name": "Gemini 2.5 Pro"},
                {"value": "claude-sonnet-4-6", "name": "Claude Sonnet 4.6"}
            ]
        },
        {
            "id": "thought_level",
            "name": "Thinking",
            "category": "thought_level",
            "type": "select",
            "currentValue": "medium",
            "options": [
                {"value": "low", "name": "Low"},
                {"value": "medium", "name": "Medium"},
                {"value": "high", "name": "High"}
            ]
        }
    ])
}

pub(super) async fn set_config_option(stdout: &mut tokio::io::Stdout, id: Value, params: &Value) {
    let mut opts = default_config_options();
    if params.get("configId").and_then(Value::as_str) == Some("model")
        && let Some(val) = params.get("value").and_then(Value::as_str)
    {
        opts[0]["currentValue"] = json!(val);
    }
    send(
        stdout,
        json!({"jsonrpc": "2.0", "id": id, "result": {"configOptions": opts}}),
    )
    .await;
}

pub(super) async fn initialize(stdout: &mut tokio::io::Stdout, id: Value, params: &Value) {
    let client_name = params
        .pointer("/clientInfo/name")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_owned();
    let agent_name = std::env::var("FAKE_AGENT_NAME").unwrap_or_else(|_| "fake-agy".to_owned());
    let agent_version = std::env::var("FAKE_VERSION").unwrap_or_else(|_| "1.5.22".to_owned());
    let rich_caps = std::env::var("FAKE_RICH_CAPS").as_deref() == Ok("1");
    let mut caps = json!({
        "loadSession": true,
        "promptCapabilities": {"image": true, "embeddedContext": true},
        "mcpCapabilities": {"http": true},
        "auth": {"logout": {}}
    });
    if rich_caps {
        caps["sessionCapabilities"] = json!({
            "list": {},
            "resume": {},
            "close": {},
            "_meta": {
                "sessionClose": true,
                "systemPromptAppend": true
            }
        });
        caps["_meta"] = json!({
            "systemPromptAppend": true,
            "sessionList": true,
            "sessionClose": true
        });
    }
    send(
        stdout,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": caps,
                "agentInfo": {"name": agent_name, "version": agent_version},
                "authMethods": [
                    {"id": "oauth-personal", "name": "Google account"},
                    {"id": "gemini-api-key", "name": "Gemini API key"},
                    {"id": "terminal-login", "name": "Terminal", "type": "terminal", "args": ["--login"]}
                ],
                "_meta": {"seenClient": client_name}
            }
        }),
    )
    .await;
}

pub(super) async fn load_or_resume(stdout: &mut tokio::io::Stdout, id: Value, params: &Value) {
    if std::env::var("FAKE_FAIL_LOAD").as_deref() == Ok("1") {
        send(
            stdout,
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32602, "message": "unknown session"}
            }),
        )
        .await;
        return;
    }
    replay(stdout, params).await;
    send(
        stdout,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "configOptions": default_config_options()
            }
        }),
    )
    .await;
}

async fn replay(stdout: &mut tokio::io::Stdout, params: &Value) {
    let count: usize = std::env::var("FAKE_REPLAY_COUNT")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1);
    let session_id = params.get("sessionId").cloned().unwrap_or(Value::Null);
    for idx in 0..count {
        let text = if count == 1 {
            "replayed".to_owned()
        } else {
            format!("replayed-{idx}")
        };
        send(
            stdout,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "user_message_chunk",
                        "content": {"type": "text", "text": text}
                    }
                }
            }),
        )
        .await;
    }
}

pub(super) async fn maybe_reject_stale_prompt(
    stdout: &mut tokio::io::Stdout,
    id: &Value,
    params: &Value,
    saw_session_cancel: bool,
) -> bool {
    let stale = std::env::var("FAKE_STALE_PROMPT_ALWAYS").as_deref() == Ok("1")
        || (std::env::var("FAKE_STALE_PROMPT_UNTIL_CANCEL").as_deref() == Ok("1")
            && !saw_session_cancel);
    if !stale {
        return false;
    }
    let sid = params
        .get("sessionId")
        .and_then(Value::as_str)
        .unwrap_or("unknown");
    send(
        stdout,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {
                "code": -32603,
                "message": format!("Can't add this prompt to session {sid}: the running prompt is waiting for a permission or question answer; answer it or send session/cancel, then send this prompt again")
            }
        }),
    )
    .await;
    true
}

async fn stall_until_cancel(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    stdout: &mut tokio::io::Stdout,
    id: Value,
    cancel_path: &str,
) {
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(msg) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        if msg.get("method").and_then(Value::as_str) == Some("session/cancel") {
            let _ = std::fs::write(cancel_path, b"session/cancel");
            send(
                stdout,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {"stopReason": "cancelled"}
                }),
            )
            .await;
            return;
        }
    }
}

async fn emit_prompt_chunks(stdout: &mut tokio::io::Stdout, session_id: &Value) {
    let interval_ms: u64 = std::env::var("FAKE_STREAM_INTERVAL_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let stream_steps: usize = std::env::var("FAKE_STREAM_STEPS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let chunks: Vec<String> = if stream_steps > 0 {
        (0..stream_steps).map(|idx| format!("c{idx}")).collect()
    } else {
        vec!["hel".to_owned(), "lo".to_owned()]
    };
    for chunk in chunks {
        if stream_steps > 0 && interval_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(interval_ms)).await;
        }
        send(
            stdout,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": chunk}
                    }
                }
            }),
        )
        .await;
    }
}

pub(super) async fn prompt(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    stdout: &mut tokio::io::Stdout,
    next_agent_id: &mut i64,
    id: Value,
    params: &Value,
) {
    let session_id = params.get("sessionId").cloned().unwrap_or(Value::Null);
    if let Ok(cancel_path) = std::env::var("FAKE_STALL_UNTIL_CANCEL_FILE") {
        stall_until_cancel(lines, stdout, id, &cancel_path).await;
        return;
    }
    emit_prompt_chunks(stdout, &session_id).await;
    if std::env::var("FAKE_EMIT_RICH").as_deref() == Ok("1") {
        send(
            stdout,
            json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {
                    "sessionId": session_id,
                    "update": {
                        "sessionUpdate": "tool_call",
                        "toolCallId": "tc_steps_1",
                        "title": "Run update_steps",
                        "kind": "other",
                        "status": "completed",
                        "rawInput": {
                            "steps": [{"title": "Check build", "status": "done"}]
                        }
                    }
                }
            }),
        )
        .await;
    }

    *next_agent_id += 1;
    let permission_id = *next_agent_id;
    send(
        stdout,
        json!({
            "jsonrpc": "2.0",
            "id": permission_id,
            "method": "session/request_permission",
            "params": {
                "sessionId": session_id,
                "toolCall": {"toolCallId": "call_1", "title": "Run tests"},
                "options": [
                    {"optionId": "allow-once", "name": "Allow", "kind": "allow_once"},
                    {"optionId": "reject-once", "name": "Reject", "kind": "reject_once"}
                ]
            }
        }),
    )
    .await;
    let mut outcome = Value::Null;
    while let Ok(Some(reply)) = lines.next_line().await {
        let Ok(reply) = serde_json::from_str::<Value>(&reply) else {
            continue;
        };
        if reply.get("method").and_then(Value::as_str) == Some("session/cancel")
            && let Ok(path) = std::env::var("FAKE_RECORD_CANCEL_FILE")
        {
            let _ = std::fs::write(path, b"session/cancel");
        }
        if reply.get("id") == Some(&json!(permission_id)) {
            outcome = reply
                .pointer("/result/outcome/optionId")
                .or_else(|| reply.pointer("/result/outcome/outcome"))
                .cloned()
                .unwrap_or(json!("cancelled"));
            if let Ok(path) = std::env::var("FAKE_PERM_OUTCOME_FILE") {
                let _ = std::fs::write(path, outcome.as_str().unwrap_or("unknown"));
            }
            break;
        }
    }

    if std::env::var("FAKE_EMIT_RICH").as_deref() == Ok("1") {
        send_rich_elicitation(lines, stdout, next_agent_id).await;
    }

    send(
        stdout,
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {"stopReason": "end_turn", "_meta": {"permission": outcome}}
        }),
    )
    .await;
}

async fn send_rich_elicitation(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    stdout: &mut tokio::io::Stdout,
    next_agent_id: &mut i64,
) {
    *next_agent_id += 1;
    let elicit_id = *next_agent_id;
    send(
        stdout,
        json!({
            "jsonrpc": "2.0",
            "id": elicit_id,
            "method": "elicitation/create",
            "params": {
                "mode": "form",
                "message": "Clarify details",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "q1": { "type": "string", "title": "Target env?", "enum": ["dev", "prod"] },
                        "q1_other": { "type": "string", "title": "Other" }
                    }
                }
            }
        }),
    )
    .await;
    while let Ok(Some(reply)) = lines.next_line().await {
        let Ok(reply) = serde_json::from_str::<Value>(&reply) else {
            continue;
        };
        if reply.get("id") == Some(&json!(elicit_id)) {
            break;
        }
    }
}

pub(super) async fn send(stdout: &mut tokio::io::Stdout, value: Value) {
    let mut line = serde_json::to_vec(&value).expect("serialize");
    line.push(b'\n');
    let _ = stdout.write_all(&line).await;
    let _ = stdout.flush().await;
}
