//! Minimal fake ACP agent for hermetic client and manager tests.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdio, supports `--version`,
//! `--login`, and `usage --json`, and implements ACP v1 (`initialize`,
//! `session/new`, `session/load`, `session/resume`, `session/list`,
//! `session/close`, `session/set_mode`, `session/set_config_option`,
//! `authenticate`, `logout`, `session/prompt`, `session/cancel`). It never
//! touches the network or a real Google account.

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let version = std::env::var("FAKE_VERSION").unwrap_or_else(|_| "1.5.22".to_owned());
    if args.iter().any(|a| a == "--version") {
        println!("{version}");
        return;
    }
    if args.first().map(String::as_str) == Some("usage") {
        let out = std::env::var("FAKE_USAGE_JSON").unwrap_or_else(|_| {
            json!({
                "status": "SUCCESS",
                "command": {
                    "name": "usage",
                    "data": {
                        "groups": [{
                            "name": "Gemini",
                            "buckets": [
                                {
                                    "id": "gemini-5h",
                                    "window": "5h",
                                    "remaining_fraction": 0.8,
                                    "reset_time": "2026-06-01T15:00:00Z"
                                },
                                {
                                    "id": "gemini-weekly",
                                    "window": "weekly",
                                    "remaining_fraction": 0.6,
                                    "reset_time": "2026-06-08T00:00:00Z"
                                }
                            ]
                        }]
                    }
                }
            })
            .to_string()
        });
        println!("{out}");
        return;
    }
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("runtime");
    if args.iter().any(|a| a == "--login") {
        runtime.block_on(run_login());
        return;
    }
    runtime.block_on(run());
}

async fn run_login() {
    println!("To sign in, visit: https://accounts.google.com/o/oauth2/v2/auth?client_id=test");
    let mut lines = BufReader::new(tokio::io::stdin()).lines();
    if let Ok(Some(code)) = lines.next_line().await
        && !code.trim().is_empty()
    {
        println!("Signed in with code.");
    }
}

async fn run() {
    let stdin = tokio::io::stdin();
    let mut lines = BufReader::new(stdin).lines();
    let mut stdout = tokio::io::stdout();
    let mut next_agent_id = 100_i64;
    let mut next_session_seq = 0_u64;
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let should_exit = handle(
            &mut lines,
            &mut stdout,
            &mut next_agent_id,
            &mut next_session_seq,
            message,
        )
        .await;
        if should_exit {
            break;
        }
    }
}

async fn handle(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    stdout: &mut tokio::io::Stdout,
    next_agent_id: &mut i64,
    next_session_seq: &mut u64,
    message: Value,
) -> bool {
    let method = message
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let id = message.get("id").cloned();
    let params = message.get("params").cloned().unwrap_or(Value::Null);
    match (method, id) {
        ("initialize", Some(id)) => initialize(stdout, id, &params).await,
        ("session/new", Some(id)) => {
            *next_session_seq += 1;
            let sid = if *next_session_seq == 1 {
                "sess_fake_1".to_owned()
            } else {
                format!("sess_fake_{}", *next_session_seq)
            };
            send(
                stdout,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "sessionId": sid,
                        "configOptions": default_config_options(),
                        "modes": {
                            "currentModeId": "default",
                            "availableModes": [
                                {"id": "default", "name": "Ask before edits"},
                                {"id": "auto_edit", "name": "Auto-accept edits"},
                                {"id": "auto", "name": "Auto"},
                                {"id": "yolo", "name": "Full access"}
                            ]
                        }
                    }
                }),
            )
            .await;
        }
        ("session/load" | "session/resume", Some(id)) => {
            load_or_resume(stdout, id, &params).await;
        }
        ("session/list", Some(id)) => {
            send(
                stdout,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "sessions": [{
                            "sessionId": "sess_fake_1",
                            "cwd": ".",
                            "title": "Fake session"
                        }]
                    }
                }),
            )
            .await;
        }
        ("session/set_config_option", Some(id)) => {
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
        ("session/set_mode" | "session/close" | "authenticate" | "logout", Some(id)) => {
            send(stdout, json!({"jsonrpc": "2.0", "id": id, "result": {}})).await;
        }
        ("session/prompt", Some(id)) => {
            prompt(lines, stdout, next_agent_id, id, &params).await;
            if let Ok(marker) = std::env::var("FAKE_EXIT_ONCE_FILE")
                && !std::path::Path::new(&marker).exists()
            {
                let _ = std::fs::write(&marker, b"1");
                return true;
            }
        }
        (method, Some(id)) => {
            send(
                stdout,
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": format!("method not found: {method}")}
                }),
            )
            .await;
        }
        _ => {}
    }
    false
}

fn default_config_options() -> Value {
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

async fn initialize(stdout: &mut tokio::io::Stdout, id: Value, params: &Value) {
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

async fn load_or_resume(stdout: &mut tokio::io::Stdout, id: Value, params: &Value) {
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

async fn prompt(
    lines: &mut tokio::io::Lines<BufReader<tokio::io::Stdin>>,
    stdout: &mut tokio::io::Stdout,
    next_agent_id: &mut i64,
    id: Value,
    params: &Value,
) {
    let session_id = params.get("sessionId").cloned().unwrap_or(Value::Null);
    for chunk in ["hel", "lo"] {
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
        if reply.get("id") == Some(&json!(permission_id)) {
            outcome = reply
                .pointer("/result/outcome/optionId")
                .cloned()
                .unwrap_or(json!("cancelled"));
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

async fn send(stdout: &mut tokio::io::Stdout, value: Value) {
    let mut line = serde_json::to_vec(&value).expect("serialize");
    line.push(b'\n');
    let _ = stdout.write_all(&line).await;
    let _ = stdout.flush().await;
}
