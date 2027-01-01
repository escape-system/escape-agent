//! JSON-RPC transport for the official `codex app-server` process.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::ChildStdin;
use tokio::sync::{Mutex as AsyncMutex, broadcast, oneshot};
use tokio::task::JoinHandle;

use super::PendingCodexPermission;
use super::events::project_codex_frame;
use crate::acp::error::{AcpError, Result};
use crate::acp::manager::AcpManagerEvent;
use crate::acp::outcome::TurnOutcomeClassification;
use crate::acp::process::RuntimeProcess;

pub(super) const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const METHOD_INITIALIZE: &str = "initialize";
pub(super) const METHOD_INITIALIZED: &str = "initialized";
pub(super) const METHOD_ACCOUNT_READ: &str = "account/read";
pub(super) const METHOD_MODEL_LIST: &str = "model/list";
pub(super) const METHOD_RATE_LIMITS_READ: &str = "account/rateLimits/read";

pub(super) struct CodexLive {
    pub(super) process: RuntimeProcess,
    pub(super) stdin: Arc<AsyncMutex<ChildStdin>>,
    pub(super) pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    pub(super) next_id: AtomicU64,
    pub(super) reader: JoinHandle<()>,
    pub(super) generation: u64,
}

pub(super) fn spawn_reader(
    stdout: tokio::process::ChildStdout,
    pending: Arc<Mutex<HashMap<u64, oneshot::Sender<Result<Value>>>>>,
    events: broadcast::Sender<AcpManagerEvent>,
    permissions: Arc<AsyncMutex<HashMap<String, PendingCodexPermission>>>,
    last_turn_errors: Arc<AsyncMutex<HashMap<String, TurnOutcomeClassification>>>,
    permission_seq: Arc<AtomicU64>,
) -> JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            let Ok(value) = serde_json::from_str::<Value>(&line) else {
                continue;
            };
            if let Some(id) = value.get("id").and_then(Value::as_u64)
                && value.get("method").is_none()
            {
                let sender = pending
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .remove(&id);
                if let Some(sender) = sender {
                    let result = if let Some(error) = value.get("error") {
                        Err(AcpError::Protocol(error.to_string()))
                    } else {
                        Ok(value.get("result").cloned().unwrap_or(Value::Null))
                    };
                    let _ = sender.send(result);
                }
                continue;
            }
            if let Some(method) = value.get("method").and_then(Value::as_str) {
                project_codex_frame(
                    method,
                    &value,
                    &events,
                    &permissions,
                    &last_turn_errors,
                    &permission_seq,
                )
                .await;
            }
        }
        let mut pending = pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for (_, sender) in pending.drain() {
            let _ = sender.send(Err(AcpError::Closed));
        }
    })
}

pub(super) async fn request_on(live: &CodexLive, method: &str, params: Value) -> Result<Value> {
    request_on_with_timeout(live, method, params, REQUEST_TIMEOUT).await
}

pub(super) async fn request_on_with_timeout(
    live: &CodexLive,
    method: &str,
    params: Value,
    timeout: Duration,
) -> Result<Value> {
    let id = live.next_id.fetch_add(1, Ordering::Relaxed);
    let (tx, rx) = oneshot::channel();
    live.pending
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(id, tx);
    let frame = json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params });
    if let Err(error) = write_frame(&live.stdin, &frame).await {
        live.pending
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&id);
        return Err(error);
    }
    match tokio::time::timeout(timeout, rx).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) => Err(AcpError::Closed),
        Err(_) => {
            live.pending
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .remove(&id);
            Err(AcpError::Timeout(timeout))
        }
    }
}

pub(super) async fn notify_on(live: &CodexLive, method: &str, params: Value) -> Result<()> {
    let frame = if params.is_null() {
        json!({ "jsonrpc": "2.0", "method": method })
    } else {
        json!({ "jsonrpc": "2.0", "method": method, "params": params })
    };
    write_frame(&live.stdin, &frame).await
}

pub(super) async fn write_frame(stdin: &AsyncMutex<ChildStdin>, frame: &Value) -> Result<()> {
    let mut line =
        serde_json::to_vec(frame).map_err(|error| AcpError::Protocol(error.to_string()))?;
    line.push(b'\n');
    let mut stdin = stdin.lock().await;
    stdin
        .write_all(&line)
        .await
        .map_err(|error| AcpError::Protocol(error.to_string()))?;
    stdin
        .flush()
        .await
        .map_err(|error| AcpError::Protocol(error.to_string()))
}
