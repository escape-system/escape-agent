//! Stdio reader/writer/stderr loops, inbound dispatch, and process-tree cleanup.

use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::process::Child;
use tokio::sync::{Semaphore, mpsc, watch};

use crate::error::{McpError, RpcError};
use crate::protocol::{Message, NewlineDecoder, Notification, Request, Response, codes};

use super::{EXIT_WAIT, MAX_INBOUND_REQUESTS, Outgoing, RESPONSE_SEND_TIMEOUT, Shared, lock};

pub(super) async fn writer_loop(
    mut stdin: tokio::process::ChildStdin,
    mut rx: mpsc::Receiver<Outgoing>,
    mut close_rx: watch::Receiver<bool>,
) {
    while let Some(item) = rx.recv().await {
        match item {
            Outgoing::Line(line) => {
                if *close_rx.borrow() {
                    break;
                }
                let write = async {
                    stdin.write_all(&line).await?;
                    stdin.write_all(b"\n").await?;
                    stdin.flush().await
                };
                tokio::select! {
                    biased;
                    _ = close_rx.changed() => break,
                    result = write => {
                        if result.is_err() {
                            break;
                        }
                    }
                }
            }
            Outgoing::Close => break,
        }
    }
    // Dropping stdin signals EOF to the child.
    drop(stdin);
}

pub(super) async fn stderr_loop(shared: Arc<Shared>, mut stderr: tokio::process::ChildStderr) {
    let mut buffer = [0_u8; 4096];
    loop {
        match stderr.read(&mut buffer).await {
            Ok(0) | Err(_) => break,
            Ok(read) => {
                shared.push_stderr(&buffer[..read]);
                let text = String::from_utf8_lossy(&buffer[..read]);
                if !text.trim().is_empty() {
                    tracing::debug!(server = %shared.server, output = %text.trim_end(), "mcp server stderr");
                }
            }
        }
    }
}

pub(super) async fn reader_loop(
    shared: Arc<Shared>,
    mut stdout: tokio::process::ChildStdout,
    notif_tx: mpsc::Sender<Notification>,
    req_tx: mpsc::Sender<Request>,
) {
    let mut decoder = NewlineDecoder::new();
    let mut buffer = [0_u8; 8192];
    loop {
        let read = match stdout.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) => {
                tracing::warn!(server = %shared.server, %error, "mcp stdout read failed");
                break;
            }
        };
        let (frames, capped) = decoder.feed(&buffer[..read]);
        if let Some(error) = capped
            && let Some(handler) = shared.handler()
        {
            handler.on_error(error.to_string());
        }
        for frame in frames {
            match Message::parse(&String::from_utf8_lossy(&frame)) {
                Ok(message) => dispatch(&shared, message, &notif_tx, &req_tx),
                Err(error) => {
                    if let Some(handler) = shared.handler() {
                        handler.on_error(format!("invalid MCP stdio frame: {error}"));
                    }
                }
            }
        }
    }

    drop(notif_tx);
    drop(req_tx);
    if shared.closed.swap(true, Ordering::SeqCst) {
        return;
    }
    let reason = exit_reason(&shared).await;
    shared.fail_pending(|| McpError::Exited(reason.clone()));
    if let Some(handler) = shared.handler()
        && !shared.close_notified.swap(true, Ordering::SeqCst)
    {
        handler.on_close(reason).await;
    }
}

pub(super) async fn notification_loop(shared: Arc<Shared>, mut rx: mpsc::Receiver<Notification>) {
    while let Some(notification) = rx.recv().await {
        if shared.closed.load(Ordering::SeqCst) {
            break;
        }
        if let Some(handler) = shared.handler() {
            handler
                .on_notification(&notification.method, notification.params)
                .await;
        }
    }
}

pub(super) async fn request_dispatcher(shared: Arc<Shared>, mut rx: mpsc::Receiver<Request>) {
    let permits = Arc::new(Semaphore::new(MAX_INBOUND_REQUESTS));
    while let Some(request) = rx.recv().await {
        let Ok(permit) = permits.clone().acquire_owned().await else {
            break;
        };
        if shared.closed.load(Ordering::SeqCst) {
            break;
        }
        let shared = shared.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let result = match shared.handler() {
                Some(handler) => handler.on_request(&request.method, request.params).await,
                None => Err(RpcError {
                    code: codes::METHOD_NOT_FOUND,
                    message: format!("unsupported method: {}", request.method),
                    data: None,
                }),
            };
            if shared.closed.load(Ordering::SeqCst) {
                return;
            }
            let response = match result {
                Ok(result) => Response::success(request.id, result),
                Err(error) => Response::failure(request.id, error),
            };
            if let Err(error) = shared
                .send_message_timeout(&Message::Response(response), RESPONSE_SEND_TIMEOUT)
                .await
            {
                tracing::warn!(server = %shared.server, %error, "failed to send MCP stdio response");
            }
        });
    }
}

fn dispatch(
    shared: &Arc<Shared>,
    message: Message,
    notif_tx: &mpsc::Sender<Notification>,
    req_tx: &mpsc::Sender<Request>,
) {
    match message {
        Message::Response(response) => {
            let sender = lock(&shared.pending).remove(&response.id);
            match sender {
                Some(sender) => {
                    let result = match (response.result, response.error) {
                        (_, Some(error)) => Err(McpError::Rpc(error)),
                        (Some(result), None) => Ok(result),
                        (None, None) => Err(McpError::Protocol(
                            "response has neither result nor error".to_owned(),
                        )),
                    };
                    let _ = sender.send(result);
                }
                None => {
                    tracing::debug!(server = %shared.server, id = %response.id, "unmatched MCP response");
                }
            }
        }
        Message::Request(request) => {
            if let Err(mpsc::error::TrySendError::Full(request)) = req_tx.try_send(request) {
                let message = "rejecting MCP server request: inbound queue full";
                tracing::warn!(server = %shared.server, id = %request.id, "{message}");
                if let Some(handler) = shared.handler() {
                    handler.on_error(message.to_owned());
                }
                let response = Response::failure(
                    request.id,
                    RpcError {
                        code: codes::INTERNAL_ERROR,
                        message: "too many concurrent server requests".to_owned(),
                        data: None,
                    },
                );
                shared.try_send_message(&Message::Response(response));
            }
        }
        Message::Notification(notification) => {
            if let Err(mpsc::error::TrySendError::Full(_)) = notif_tx.try_send(notification) {
                let message = "dropping MCP notification: inbound queue full";
                tracing::warn!(server = %shared.server, "{message}");
                if let Some(handler) = shared.handler() {
                    handler.on_error(message.to_owned());
                }
            }
        }
    }
}

async fn exit_reason(shared: &Shared) -> String {
    let started = tokio::time::Instant::now();
    let mut status = None;
    while started.elapsed() < EXIT_WAIT {
        let exited = {
            let mut guard = lock(&shared.process);
            match guard.as_mut() {
                Some(child) => child.try_wait().ok().flatten(),
                None => None,
            }
        };
        if let Some(exited) = exited {
            status = Some(exited);
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let tail = shared.stderr_tail();
    let base = match status {
        Some(status) => match status.code() {
            Some(code) => format!("MCP server process exited with code {code}"),
            None => "MCP server process exited".to_owned(),
        },
        None => "MCP server process exited".to_owned(),
    };
    if tail.is_empty() {
        base
    } else {
        format!("{base}: {tail}")
    }
}

pub(super) fn kill_tree(child: &mut Child) {
    let pid = child.id();
    #[cfg(unix)]
    if let Some(pid) = pid {
        // Negative pid signals the process group created at spawn.
        let _ = std::process::Command::new("kill")
            .arg("-TERM")
            .arg("--")
            .arg(format!("-{pid}"))
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1_500);
        while std::time::Instant::now() < deadline {
            if matches!(child.try_wait(), Ok(Some(_))) {
                return;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
    }
    #[cfg(windows)]
    if let Some(pid) = pid {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut taskkill = std::process::Command::new("taskkill");
        taskkill
            .args(["/PID", &pid.to_string(), "/T", "/F"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW);
        let _ = taskkill.status();
    }
    let _ = child.start_kill();
}
