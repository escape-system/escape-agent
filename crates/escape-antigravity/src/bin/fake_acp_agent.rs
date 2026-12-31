//! Minimal fake ACP agent for hermetic client and manager tests.
//!
//! Speaks newline-delimited JSON-RPC 2.0 on stdio, supports `--version`,
//! `--login`, and `usage --json`, and implements ACP v1 (`initialize`,
//! `session/new`, `session/load`, `session/resume`, `session/list`,
//! `session/close`, `session/set_mode`, `session/set_config_option`,
//! `authenticate`, `logout`, `session/prompt`, `session/cancel`). It never
//! touches the network or a real Google account.

#[path = "fake_acp_agent/handlers.rs"]
mod handlers;

use handlers::{default_config_options, initialize, load_or_resume, prompt, send};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, BufReader};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let version = std::env::var("FAKE_VERSION").unwrap_or_else(|_| "1.5.22".to_owned());
    if let Ok(log_path) = std::env::var("FAKE_ARGV_LOG") {
        use std::io::Write as _;
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(log_path)
        {
            let _ = writeln!(file, "{}", json!({"argv": args, "version": version}));
        }
    }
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
    println!(
        "Open the following link to authenticate the ACP server: https://accounts.google.com/o/oauth2/auth?client_id=test&redirect_uri=https%3A%2F%2Fantigravity.google%2Foauth-callback&response_type=code&state=fake_state_123"
    );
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
    let mut saw_session_cancel = false;
    while let Ok(Some(line)) = lines.next_line().await {
        let Ok(message) = serde_json::from_str::<Value>(&line) else {
            continue;
        };
        let should_exit = handle(
            &mut lines,
            &mut stdout,
            &mut next_agent_id,
            &mut next_session_seq,
            &mut saw_session_cancel,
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
    saw_session_cancel: &mut bool,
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
            handlers::set_config_option(stdout, id, &params).await;
        }
        ("session/set_mode" | "session/close" | "authenticate" | "logout", Some(id)) => {
            send(stdout, json!({"jsonrpc": "2.0", "id": id, "result": {}})).await;
        }
        ("session/cancel", None) => {
            *saw_session_cancel = true;
            if let Ok(path) = std::env::var("FAKE_RECORD_CANCEL_FILE") {
                let _ = std::fs::write(path, b"session/cancel");
            }
        }
        ("session/prompt", Some(id)) => {
            if handlers::maybe_reject_stale_prompt(stdout, &id, &params, *saw_session_cancel).await
            {
                return false;
            }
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
