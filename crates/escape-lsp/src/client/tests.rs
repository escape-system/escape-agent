use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use parking_lot::Mutex as SyncMutex;
use serde_json::{Value, json};
use tokio::sync::broadcast::error::TryRecvError;
use tokio::sync::{Mutex as AsyncMutex, broadcast, mpsc, watch};

use crate::LspEvent;
use crate::diagnostics::DiagnosticsCache;
use crate::error::LspError;
use crate::rpc::{RequestId, RpcError, RpcMessage};
use crate::uri::path_to_uri;

use super::io::schedule_debounce;
use super::types::{DIAGNOSTICS_DEBOUNCE, DIAGNOSTICS_WAIT};
use super::{Inner, LspClient};

fn build_test_client(
    server_id: &str,
    root: PathBuf,
    exited: bool,
    request_timeout: Duration,
    stdin: Option<tokio::process::ChildStdin>,
    child: Option<tokio::process::Child>,
) -> (LspClient, broadcast::Receiver<LspEvent>) {
    let (events, receiver) = broadcast::channel(64);
    let (diag_seq, _) = watch::channel(HashMap::new());
    let (stopped, _) = watch::channel(exited);
    let root_uri = path_to_uri(&root);
    let inner = Arc::new(Inner {
        server_id: server_id.to_owned(),
        server_name: server_id.to_owned(),
        root,
        root_uri,
        stdin: AsyncMutex::new(stdin),
        child: AsyncMutex::new(child),
        next_id: AtomicI64::new(1),
        pending: SyncMutex::new(HashMap::new()),
        diagnostics: SyncMutex::new(DiagnosticsCache::default()),
        open_files: SyncMutex::new(HashMap::new()),
        settings: json!({ "fake": { "enabled": true } }),
        capabilities: SyncMutex::new(Value::Null),
        pull_supported: AtomicBool::new(false),
        events,
        in_flight: AtomicUsize::new(0),
        last_used: SyncMutex::new(Instant::now()),
        exited: AtomicBool::new(exited),
        shutdown_started: AtomicBool::new(false),
        stopped,
        response_tx: SyncMutex::new(None),
        response_writer: SyncMutex::new(None),
        diag_seq,
        debounce_pending: SyncMutex::new(HashSet::new()),
        debouncing: AtomicBool::new(false),
        stderr: SyncMutex::new(String::new()),
        request_timeout,
        diagnostics_wait: DIAGNOSTICS_WAIT,
        pid: None,
    });
    (LspClient { inner }, receiver)
}

pub(crate) fn test_exited(server_id: &str, root: PathBuf) -> LspClient {
    build_test_client(server_id, root, true, Duration::from_secs(1), None, None).0
}

fn diag(message: &str) -> Value {
    json!({
        "range": {
            "start": { "line": 0, "character": 0 },
            "end": { "line": 0, "character": 1 }
        },
        "severity": 1,
        "message": message,
    })
}

#[tokio::test]
async fn other_file_diagnostics_do_not_wake_wait_with_stale_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let file_a = root.join("a.rs");
    let file_b = root.join("b.rs");
    let (client, _) = build_test_client("test", root, false, Duration::from_secs(1), None, None);

    client
        .inner
        .diagnostics
        .lock()
        .put_push(&file_a, Some(1), vec![diag("stale")]);
    client.inner.bump_diagnostics(&file_a);
    let baseline = client.inner.diagnostics_sequence(&file_a);

    let inner = Arc::clone(&client.inner);
    let a_task = file_a.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(30)).await;
        inner
            .diagnostics
            .lock()
            .put_push(&file_b, Some(1), vec![diag("other-1")]);
        inner.bump_diagnostics(&file_b);

        tokio::time::sleep(Duration::from_millis(180)).await;
        inner
            .diagnostics
            .lock()
            .put_push(&file_b, Some(2), vec![diag("other-2")]);
        inner.bump_diagnostics(&file_b);

        tokio::time::sleep(Duration::from_millis(120)).await;
        inner
            .diagnostics
            .lock()
            .put_push(&a_task, Some(2), vec![diag("fresh")]);
        inner.bump_diagnostics(&a_task);
    });

    let started = Instant::now();
    let result = client
        .inner
        .wait_for_diagnostics(&file_a, baseline, Duration::from_millis(900))
        .await
        .expect("fresh diagnostics for a.rs");
    assert_eq!(result.push[0]["message"], Value::from("fresh"));
    assert!(
        started.elapsed() >= Duration::from_millis(280),
        "must not wake early on file_b updates; elapsed={:?}",
        started.elapsed()
    );
}

#[tokio::test]
async fn diagnostics_sequence_wraparound_wakes_waiter() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let file_a = root.join("a.rs");
    let (client, _) = build_test_client("test", root, false, Duration::from_secs(1), None, None);

    let path_for_map = file_a.clone();
    client.inner.diag_seq.send_modify(|map| {
        map.insert(path_for_map, u64::MAX);
    });
    let baseline = client.inner.diagnostics_sequence(&file_a);
    assert_eq!(baseline, u64::MAX);

    let inner = Arc::clone(&client.inner);
    let path_for_task = file_a.clone();
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(200)).await;
        inner
            .diagnostics
            .lock()
            .put_push(&path_for_task, Some(1), vec![diag("wrapped")]);
        inner.bump_diagnostics(&path_for_task);
    });

    let result = client
        .inner
        .wait_for_diagnostics(&file_a, baseline, Duration::from_secs(2))
        .await
        .expect("wrapped update must wake waiter");
    assert_eq!(result.push[0]["message"], Value::from("wrapped"));
    assert_eq!(client.inner.diagnostics_sequence(&file_a), 0);
}

#[tokio::test]
async fn schedule_debounce_does_not_emit_after_shutdown() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let file_a = root.join("a.rs");
    let uri_a = path_to_uri(&file_a);
    let (client, mut events) =
        build_test_client("test", root, false, Duration::from_secs(1), None, None);

    client.inner.debounce_pending.lock().insert(file_a);
    schedule_debounce(Arc::clone(&client.inner));

    client.inner.shutdown_started.store(true, Ordering::Release);
    client.inner.mark_stopped();

    client.inner.dispatch(RpcMessage::Notification {
        method: "textDocument/publishDiagnostics".into(),
        params: json!({
            "uri": uri_a,
            "version": 1,
            "diagnostics": [diag("late")],
        }),
    });

    tokio::time::sleep(DIAGNOSTICS_DEBOUNCE + Duration::from_millis(80)).await;
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
    assert!(client.inner.debounce_pending.lock().is_empty());
}

#[tokio::test]
async fn failed_did_open_does_not_record_open_files() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let file_a = root.join("a.rs");
    std::fs::write(&file_a, "fn main() {}\n").unwrap();
    let (client, _) = build_test_client("test", root, false, Duration::from_secs(1), None, None);

    let err = client.touch_file(&file_a, false).await.unwrap_err();
    assert!(matches!(err, LspError::Rpc(RpcError::Closed)), "{err:?}");
    assert!(client.inner.open_files.lock().is_empty());
}

#[test]
fn dispatch_server_request_does_not_block_when_response_queue_is_full() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (client, _) = build_test_client("test", root, false, Duration::from_secs(1), None, None);
    let (tx, mut rx) = mpsc::channel(2);
    *client.inner.response_tx.lock() = Some(tx);

    for id in 1..=5_i64 {
        client.inner.dispatch(RpcMessage::Request {
            id: RequestId::Number(id),
            method: "workspace/configuration".into(),
            params: json!({ "items": [{ "section": "fake" }] }),
        });
    }

    let first = rx.try_recv().expect("first queued response");
    let second = rx.try_recv().expect("second queued response");
    assert_eq!(first["id"], 1);
    assert_eq!(second["id"], 2);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn concurrent_shutdown_waiter_waits_past_two_seconds() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let (client, _) = build_test_client("test", root, false, Duration::from_secs(1), None, None);
    client.inner.shutdown_started.store(true, Ordering::Release);

    let inner = Arc::clone(&client.inner);
    tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(2300)).await;
        inner.exited.store(true, Ordering::Release);
    });

    client.shutdown().await;
    assert!(
        client.is_exited(),
        "concurrent shutdown waiter returned before primary finished"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn request_timeout_bounds_cancel_write_when_stdin_is_blocked() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let mut child = tokio::process::Command::new("sh")
        .args(["-c", "sleep 5"])
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .expect("spawn sleep");
    let stdin = child.stdin.take();
    let (client, _) = build_test_client(
        "test",
        root,
        false,
        Duration::from_millis(100),
        stdin,
        Some(child),
    );

    let inner = Arc::clone(&client.inner);
    let holder = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(20)).await;
        let _guard = inner.stdin.lock().await;
        tokio::time::sleep(Duration::from_secs(3)).await;
    });

    let started = Instant::now();
    let err = client
        .inner
        .request_timeout("textDocument/hover", json!({}), Duration::from_millis(120))
        .await
        .unwrap_err();
    assert!(matches!(err, LspError::Timeout { .. }), "{err:?}");
    assert!(
        started.elapsed() < Duration::from_millis(1200),
        "cancel write blocked past timeout: {:?}",
        started.elapsed()
    );

    holder.abort();
    let _ = holder.await;
    client.force_kill().await;
}
