//! Reader, response-writer, and stderr loops plus diagnostics debouncing.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncReadExt, BufReader};
use tokio::process::{ChildStderr, ChildStdout};
use tokio::sync::mpsc;

use crate::rpc::{FrameReader, RpcError};
use crate::{LspDiagnosticsEvent, LspEvent};

use super::Inner;
use super::types::DIAGNOSTICS_DEBOUNCE;

pub(super) const SERVER_RESPONSE_QUEUE_CAPACITY: usize = 256;
pub(super) const SERVER_RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

pub(super) fn schedule_debounce(inner: Arc<Inner>) {
    if inner.shutdown_started.load(Ordering::Acquire) || inner.exited.load(Ordering::Acquire) {
        inner.debounce_pending.lock().clear();
        return;
    }
    if inner.debouncing.swap(true, Ordering::AcqRel) {
        return;
    }
    tokio::spawn(async move {
        let mut stopped = inner.stopped.subscribe();
        let cancelled = if *stopped.borrow() {
            true
        } else {
            tokio::select! {
                () = tokio::time::sleep(DIAGNOSTICS_DEBOUNCE) => false,
                _ = stopped.wait_for(|&is_stopped| is_stopped) => true,
            }
        };
        if cancelled
            || inner.shutdown_started.load(Ordering::Acquire)
            || inner.exited.load(Ordering::Acquire)
        {
            inner.debounce_pending.lock().clear();
            inner.debouncing.store(false, Ordering::Release);
            return;
        }
        let paths: Vec<PathBuf> = inner.debounce_pending.lock().drain().collect();
        inner.debouncing.store(false, Ordering::Release);
        for path in paths {
            if inner.shutdown_started.load(Ordering::Acquire)
                || inner.exited.load(Ordering::Acquire)
            {
                inner.debounce_pending.lock().clear();
                return;
            }
            let _ = inner
                .events
                .send(LspEvent::Diagnostics(LspDiagnosticsEvent {
                    server_id: inner.server_id.clone(),
                    path: path.to_string_lossy().into_owned(),
                }));
        }
        if !inner.debounce_pending.lock().is_empty() {
            schedule_debounce(inner);
        }
    });
}

pub(super) async fn response_writer_loop(inner: Weak<Inner>, mut receiver: mpsc::Receiver<Value>) {
    while let Some(response) = receiver.recv().await {
        let Some(inner) = inner.upgrade() else {
            break;
        };
        if inner.shutdown_started.load(Ordering::Acquire) || inner.exited.load(Ordering::Acquire) {
            break;
        }
        match tokio::time::timeout(SERVER_RESPONSE_WRITE_TIMEOUT, inner.write(&response)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => {
                tracing::debug!(
                    server = %inner.server_id,
                    error = %error,
                    "failed to answer server request"
                );
                if matches!(error, RpcError::Closed) {
                    break;
                }
            }
            Err(_) => {
                tracing::warn!(
                    server = %inner.server_id,
                    timeout_ms = u64::try_from(SERVER_RESPONSE_WRITE_TIMEOUT.as_millis())
                        .unwrap_or(u64::MAX),
                    "timed out writing response to server request; stopping response writer"
                );
                // A cancelled write_all may have written a partial frame; stop
                // draining queued responses rather than desyncing framing.
                inner.response_tx.lock().take();
                break;
            }
        }
    }
}

pub(super) async fn read_loop(inner: Arc<Inner>, mut reader: FrameReader<BufReader<ChildStdout>>) {
    loop {
        match reader.read_message().await {
            Ok(Some(message)) => inner.dispatch(message),
            Ok(None) => break,
            Err(error) => {
                tracing::debug!(server = %inner.server_id, error = %error, "LSP reader stopping");
                break;
            }
        }
    }
    inner.response_tx.lock().take();
    inner.fail_pending();
    let mut guard = inner.child.lock().await;
    if let Some(child) = guard.as_mut()
        && tokio::time::timeout(Duration::from_secs(2), child.wait())
            .await
            .is_err()
    {
        crate::command::kill_tree(child);
        let _ = tokio::time::timeout(Duration::from_secs(1), child.wait()).await;
    }
    guard.take();
    drop(guard);
    inner.exited.store(true, Ordering::Release);
}

pub(super) async fn stderr_loop(inner: Arc<Inner>, mut stderr: ChildStderr) {
    let mut buffer = [0_u8; 4096];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => inner.append_stderr(&buffer[..read]),
        }
    }
}
