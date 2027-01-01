//! Projects Codex app-server notifications onto the shared ACP event bus.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Value, json};
use tokio::sync::{Mutex as AsyncMutex, broadcast};

use super::PendingCodexPermission;
use crate::acp::manager::{AcpManagerEvent, PendingPermissionSnapshot, PermissionChoiceSnapshot};
use crate::acp::outcome::{SessionDisposition, TurnFailureKind, TurnOutcomeClassification};

pub(super) async fn project_codex_frame(
    method: &str,
    frame: &Value,
    events: &broadcast::Sender<AcpManagerEvent>,
    permissions: &Arc<AsyncMutex<HashMap<String, PendingCodexPermission>>>,
    last_turn_errors: &Arc<AsyncMutex<HashMap<String, TurnOutcomeClassification>>>,
    permission_seq: &Arc<AtomicU64>,
) {
    let params = frame.get("params").cloned().unwrap_or(Value::Null);
    let thread_id = params
        .get("threadId")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    match method {
        "item/agentMessage/delta" => emit_text(events, thread_id, "agent_message_chunk", &params),
        "item/reasoning/textDelta" | "item/reasoning/summaryTextDelta" => {
            emit_text(events, thread_id, "agent_thought_chunk", &params);
        }
        "item/started" | "item/completed" => emit_tool(events, thread_id, method, &params),
        "item/commandExecution/outputDelta" => emit_command_delta(events, thread_id, &params),
        "turn/completed" => {
            emit_turn_completed(events, last_turn_errors, thread_id, &params).await;
        }
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            emit_approval(
                method,
                frame,
                events,
                permissions,
                permission_seq,
                thread_id,
                &params,
            )
            .await;
        }
        _ => {}
    }
}

fn emit_text(
    events: &broadcast::Sender<AcpManagerEvent>,
    session_id: String,
    update: &str,
    params: &Value,
) {
    let Some(text) = params.get("delta").and_then(Value::as_str) else {
        return;
    };
    let _ = events.send(AcpManagerEvent::SessionUpdate {
        session_id,
        update: json!({
            "sessionUpdate": update,
            "content": { "type": "text", "text": text },
        }),
    });
}

fn emit_tool(
    events: &broadcast::Sender<AcpManagerEvent>,
    session_id: String,
    method: &str,
    params: &Value,
) {
    let item = params.get("item").cloned().unwrap_or(Value::Null);
    let id = item
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("codex-item");
    let kind = item.get("type").and_then(Value::as_str).unwrap_or("other");
    let name = codex_item_tool_name(kind);
    let started = method == "item/started";
    let _ = events.send(AcpManagerEvent::SessionUpdate {
        session_id,
        update: json!({
            "sessionUpdate": if started { "tool_call" } else { "tool_call_update" },
            "toolCallId": id,
            "name": name,
            "kind": kind,
            "status": if started { "in_progress" } else { "completed" },
            "rawInput": item,
            "title": name,
        }),
    });
}

fn emit_command_delta(
    events: &broadcast::Sender<AcpManagerEvent>,
    session_id: String,
    params: &Value,
) {
    let id = params
        .get("itemId")
        .and_then(Value::as_str)
        .unwrap_or("codex-command");
    let text = params.get("delta").and_then(Value::as_str).unwrap_or("");
    let _ = events.send(AcpManagerEvent::SessionUpdate {
        session_id,
        update: json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": id,
            "status": "in_progress",
            "rawOutput": text,
        }),
    });
}

async fn emit_turn_completed(
    events: &broadcast::Sender<AcpManagerEvent>,
    last_turn_errors: &Arc<AsyncMutex<HashMap<String, TurnOutcomeClassification>>>,
    session_id: String,
    params: &Value,
) {
    let status = params
        .pointer("/turn/status")
        .and_then(Value::as_str)
        .unwrap_or("completed");
    if status == "failed" {
        let failure = parse_turn_failure(params);
        last_turn_errors
            .lock()
            .await
            .insert(session_id.clone(), failure.clone());
        let _ = events.send(AcpManagerEvent::TurnFailed {
            session_id,
            failure,
        });
        return;
    }
    let stop = if status == "interrupted" {
        "cancelled"
    } else {
        "end_turn"
    };
    let _ = events.send(AcpManagerEvent::TurnCompleted {
        session_id,
        stop_reason: stop.to_owned(),
    });
}

fn parse_turn_failure(params: &Value) -> TurnOutcomeClassification {
    let message = params
        .pointer("/turn/error/message")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Codex turn failed.")
        .to_owned();
    let code = params
        .pointer("/turn/error/codexErrorInfo")
        .and_then(|info| match info {
            Value::String(label) => {
                let trimmed = label.trim();
                (!trimmed.is_empty()).then(|| trimmed.to_owned())
            }
            Value::Object(map) => map.keys().next().cloned(),
            _ => None,
        });
    TurnOutcomeClassification {
        kind: TurnFailureKind::ProviderError,
        message,
        code,
        retryable: false,
        reset_at: None,
        verification_url: None,
        disposition: SessionDisposition::Reusable,
        resume_with: None,
    }
}

async fn emit_approval(
    method: &str,
    frame: &Value,
    events: &broadcast::Sender<AcpManagerEvent>,
    permissions: &Arc<AsyncMutex<HashMap<String, PendingCodexPermission>>>,
    permission_seq: &Arc<AtomicU64>,
    thread_id: String,
    params: &Value,
) {
    let request_id = format!("perm_{}", permission_seq.fetch_add(1, Ordering::Relaxed));
    let command = params
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let execute = method.contains("command");
    let snapshot = PendingPermissionSnapshot {
        request_id: request_id.clone(),
        session_id: thread_id.clone(),
        tool_call_id: params
            .get("itemId")
            .and_then(Value::as_str)
            .unwrap_or("codex-approval")
            .to_owned(),
        title: command.clone(),
        kind: Some(if execute { "execute" } else { "edit" }.to_owned()),
        command,
        mcp_server_name: None,
        mcp_tool_name: None,
        options: vec![
            PermissionChoiceSnapshot {
                option_id: "allow_once".to_owned(),
                name: "Allow".to_owned(),
                kind: "allow_once".to_owned(),
                security_warning: None,
            },
            PermissionChoiceSnapshot {
                option_id: "reject_once".to_owned(),
                name: "Reject".to_owned(),
                kind: "reject_once".to_owned(),
                security_warning: None,
            },
        ],
    };
    if let Some(rpc_id) = frame.get("id").cloned() {
        permissions.lock().await.insert(
            request_id,
            PendingCodexPermission {
                rpc_id,
                session_id: thread_id,
                snapshot: snapshot.clone(),
            },
        );
    }
    let _ = events.send(AcpManagerEvent::PermissionRequested { request: snapshot });
}

fn codex_item_tool_name(kind: &str) -> &'static str {
    match kind {
        "commandExecution" => "shell",
        "fileChange" => "edit",
        "mcpToolCall" => "mcp",
        "webSearch" => "websearch",
        _ => "tool",
    }
}
