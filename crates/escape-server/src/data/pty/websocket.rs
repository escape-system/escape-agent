//! WebSocket attach for `/api/pty/:id/connect`.
//!
//! Uses a per-terminal `watch` channel (no global broadcast lag or double byte
//! copies), UTF-8-boundary-safe chunking, explicit `truncated` cursor resets
//! with redraw nudge, a dedicated outbound writer task with bounded queue and
//! send timeout (so slow clients never block `q`/`Ctrl-C` input), and 20 s
//! WebSocket ping keepalives.
//!
//! Protocol v2 (`?protocol=2`) separates control frames (`Text` JSON) from raw
//! PTY output (`Binary`) so leading `0x00` bytes in terminal output are never
//! misclassified as control frames. Legacy callers omit `protocol` and continue
//! to receive `0x00`-prefixed binary control frames.

use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use escape_pty::{PtyManager, utf8_chunk_end};
use escape_types::ApiError;
use futures_util::{SinkExt, StreamExt};
use serde_json::json;
use tokio::sync::mpsc;
use tokio::time::{Instant, MissedTickBehavior, timeout};

use crate::AppState;
use crate::data::location;
use crate::data::query_error;
use crate::error::Respond;

use super::types::ConnectParams;

/// Bounded replay frames, matching the upstream `REPLAY_CHUNK`.
const REPLAY_CHUNK: usize = 64 * 1024;
/// Maximum queued outbound frames before coalescing in the ring buffer.
const OUTBOUND_CAPACITY: usize = 64;
/// Timeout for writing a single frame (or ping) to a peer socket.
const SEND_TIMEOUT: Duration = Duration::from_secs(10);
/// Keepalive ping cadence so reverse proxies do not drop idle shells.
const PING_INTERVAL: Duration = Duration::from_secs(20);

enum Outbound {
    Frame(Message),
    Close(u16, &'static str),
}

/// `GET /api/pty/:id/connect` — the WebSocket attach.
pub async fn connect(
    State(state): State<AppState>,
    AxumPath(id): AxumPath<String>,
    headers: HeaderMap,
    params: Result<Query<ConnectParams>, QueryRejection>,
    ws: WebSocketUpgrade,
) -> Response {
    let Query(params) = match params {
        Ok(params) => params,
        Err(error) => return query_error(error).respond(),
    };
    let Some(manager) = state.pty().cloned() else {
        return ApiError::service_unavailable("pty manager not available").respond();
    };
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let Some(ticket) = params.ticket.as_deref().filter(|ticket| !ticket.is_empty()) else {
        return StatusCode::FORBIDDEN.into_response();
    };
    // Single use, scoped to this terminal and location, consumed before the
    // upgrade completes.
    if !state.tickets().consume(ticket, &id, &resolved.directory) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let cursor = parse_cursor(params.cursor.as_deref());
    let protocol_v2 = params.protocol == Some(2);
    ws.on_upgrade(move |socket| attach(manager, id, cursor, protocol_v2, socket))
}

/// Parse the `cursor` query: `-1` tails the stream, an offset replays from it,
/// and anything else means "oldest retained".
fn parse_cursor(raw: Option<&str>) -> Option<u64> {
    let raw = raw?;
    if raw == "-1" {
        return Some(u64::MAX);
    }
    raw.parse::<u64>().ok()
}

fn spawn_writer_task(
    mut sink: futures_util::stream::SplitSink<WebSocket, Message>,
    mut out_rx: mpsc::Receiver<Outbound>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut ping = tokio::time::interval_at(Instant::now() + PING_INTERVAL, PING_INTERVAL);
        ping.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                item = out_rx.recv() => match item {
                    Some(Outbound::Frame(frame)) => {
                        if !matches!(timeout(SEND_TIMEOUT, sink.send(frame)).await, Ok(Ok(()))) {
                            break;
                        }
                    }
                    Some(Outbound::Close(code, reason)) => {
                        let _ = timeout(
                            SEND_TIMEOUT,
                            sink.send(Message::Close(Some(CloseFrame {
                                code,
                                reason: reason.into(),
                            }))),
                        )
                        .await;
                        break;
                    }
                    None => break,
                },
                _ = ping.tick() => {
                    if !matches!(
                        timeout(SEND_TIMEOUT, sink.send(Message::Ping(Bytes::new()))).await,
                        Ok(Ok(()))
                    ) {
                        break;
                    }
                }
            }
        }
    })
}

async fn attach(
    manager: Arc<PtyManager>,
    id: String,
    cursor: Option<u64>,
    protocol_v2: bool,
    socket: WebSocket,
) {
    let Some(info) = manager.info(&id) else {
        close_socket(socket, 4404, "session not found").await;
        return;
    };
    if !info.running {
        close_socket(socket, 4404, "session exited").await;
        return;
    }

    // Subscribe to the per-terminal watch before replay so no output produced
    // during handshake can slip between replay and live delivery.
    let Ok(mut watch_rx) = manager.watch_output(&id) else {
        close_socket(socket, 4404, "session not found").await;
        return;
    };
    let Ok(replay) = manager.replay(&id, cursor) else {
        close_socket(socket, 4404, "session not found").await;
        return;
    };

    let (sink, mut stream) = socket.split();
    let (out_tx, out_rx) = mpsc::channel::<Outbound>(OUTBOUND_CAPACITY);
    let writer_task = spawn_writer_task(sink, out_rx);

    let handshake_truncated = replay.truncated && cursor != Some(0);
    if !enqueue_bytes(&out_tx, &replay.bytes).await
        || out_tx
            .send(Outbound::Frame(meta_frame(
                replay.cursor,
                handshake_truncated,
                protocol_v2,
            )))
            .await
            .is_err()
    {
        drop(out_tx);
        let _ = writer_task.await;
        return;
    }

    let mut sent = replay.cursor;
    let mut dirty = false;
    let mut retry_tick = tokio::time::interval(Duration::from_millis(16));
    retry_tick.set_missed_tick_behavior(MissedTickBehavior::Skip);

    loop {
        if dirty && !try_flush(&manager, &id, &out_tx, &mut sent, protocol_v2, &mut dirty) {
            break;
        }
        tokio::select! {
            changed = watch_rx.changed() => {
                if changed.is_err() {
                    break;
                }
                let (end_byte, running) = *watch_rx.borrow_and_update();
                if end_byte > sent {
                    dirty = true;
                    if !try_flush(&manager, &id, &out_tx, &mut sent, protocol_v2, &mut dirty) {
                        break;
                    }
                }
                if !running {
                    let _ = try_flush(&manager, &id, &out_tx, &mut sent, protocol_v2, &mut dirty);
                    let _ = out_tx.try_send(Outbound::Close(4404, "session exited"));
                    break;
                }
            }
            _ = retry_tick.tick(), if dirty => {
                if !try_flush(&manager, &id, &out_tx, &mut sent, protocol_v2, &mut dirty) {
                    break;
                }
            }
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let _ = manager.write(&id, text.as_str().as_bytes());
                }
                Some(Ok(Message::Binary(data))) => {
                    if let Ok(text) = std::str::from_utf8(&data) {
                        let _ = manager.write(&id, text.as_bytes());
                    }
                }
                Some(Ok(Message::Pong(_) | Message::Ping(_))) => {}
                Some(Ok(Message::Close(_)) | Err(_)) | None => break,
            }
        }
    }

    drop(out_tx);
    let _ = writer_task.await;
}

/// Non-blocking flush from the ring buffer into the bounded writer channel.
///
/// Returns `false` only when the writer task has disconnected. When the channel
/// is full, `dirty` stays `true` so inbound input (`q`, `Ctrl-C`) remains
/// responsive while output coalesces in the ring buffer.
fn try_flush(
    manager: &PtyManager,
    id: &str,
    out_tx: &mpsc::Sender<Outbound>,
    sent: &mut u64,
    protocol_v2: bool,
    dirty: &mut bool,
) -> bool {
    let Ok(output) = manager.replay(id, Some(*sent)) else {
        *dirty = false;
        return true;
    };
    if output.cursor <= *sent {
        *dirty = false;
        return true;
    }

    if output.truncated {
        // The ring evicted bytes after `*sent`. Never concatenate mid-escape
        // bytes onto the client VT parser; reset the client cursor and trigger
        // a SIGWINCH redraw so alt-screen apps like `btop` repaint cleanly.
        match out_tx.try_send(Outbound::Frame(meta_frame(
            output.cursor,
            true,
            protocol_v2,
        ))) {
            Ok(()) => {
                *sent = output.cursor;
                *dirty = false;
                let _ = manager.nudge_redraw(id);
                return true;
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                *dirty = true;
                return true;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
        }
    }

    let mut remaining = output.bytes.as_ref();
    let mut advanced = 0_u64;
    while !remaining.is_empty() {
        let len = utf8_chunk_end(remaining, REPLAY_CHUNK);
        let chunk = Bytes::copy_from_slice(&remaining[..len]);
        match out_tx.try_send(Outbound::Frame(Message::Binary(chunk))) {
            Ok(()) => {
                remaining = &remaining[len..];
                advanced = advanced.saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
            }
            Err(mpsc::error::TrySendError::Full(_)) => {
                *sent = sent.saturating_add(advanced);
                *dirty = true;
                return true;
            }
            Err(mpsc::error::TrySendError::Closed(_)) => return false,
        }
    }
    *sent = output.cursor;
    *dirty = false;
    true
}

async fn enqueue_bytes(out_tx: &mpsc::Sender<Outbound>, bytes: &[u8]) -> bool {
    let mut remaining = bytes;
    while !remaining.is_empty() {
        let len = utf8_chunk_end(remaining, REPLAY_CHUNK);
        let chunk = Bytes::copy_from_slice(&remaining[..len]);
        if out_tx
            .send(Outbound::Frame(Message::Binary(chunk)))
            .await
            .is_err()
        {
            return false;
        }
        remaining = &remaining[len..];
    }
    true
}

fn meta_frame(cursor: u64, truncated: bool, protocol_v2: bool) -> Message {
    let payload = if truncated {
        json!({ "cursor": cursor, "truncated": true }).to_string()
    } else {
        json!({ "cursor": cursor }).to_string()
    };
    if protocol_v2 {
        Message::Text(payload.into())
    } else {
        let mut frame = Vec::with_capacity(payload.len() + 1);
        frame.push(0);
        frame.extend_from_slice(payload.as_bytes());
        Message::Binary(frame.into())
    }
}

async fn close_socket(mut socket: WebSocket, code: u16, reason: &str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}
