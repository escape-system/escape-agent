//! WebSocket attach for `/api/pty/:id/connect`.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::ws::{CloseFrame, Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path as AxumPath, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use escape_pty::{PtyEvent, PtyManager};
use escape_types::ApiError;
use futures_util::SinkExt;
use futures_util::StreamExt;
use futures_util::stream::SplitSink;
use serde_json::json;
use tokio::sync::broadcast::error::RecvError;

use crate::AppState;
use crate::data::location;
use crate::data::query_error;
use crate::error::Respond;

use super::types::ConnectParams;

/// Bounded replay frames, matching the upstream `REPLAY_CHUNK`.
const REPLAY_CHUNK: usize = 64 * 1024;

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
    ws.on_upgrade(move |socket| attach(manager, id, cursor, socket))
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

async fn attach(manager: Arc<PtyManager>, id: String, cursor: Option<u64>, socket: WebSocket) {
    let Some(info) = manager.info(&id) else {
        close_socket(socket, 4404, "session not found").await;
        return;
    };
    if !info.running {
        close_socket(socket, 4404, "session exited").await;
        return;
    }

    // Subscribe before replay: anything produced after the snapshot is either
    // already covered by the replay cursor or delivered as a live event.
    let mut events = manager.subscribe();
    let Ok(replay) = manager.replay(&id, cursor) else {
        close_socket(socket, 4404, "session not found").await;
        return;
    };

    let (mut sink, mut stream) = socket.split();
    if send_bytes(&mut sink, &replay.bytes).await.is_err()
        || send_meta(&mut sink, replay.cursor).await.is_err()
    {
        return;
    }
    let mut sent = replay.cursor;

    loop {
        tokio::select! {
            event = events.recv() => match event {
                Ok(PtyEvent::Output { id: event_id, .. }) if event_id == id => {
                    if !flush(&manager, &id, &mut sink, &mut sent).await {
                        return;
                    }
                }
                Ok(PtyEvent::Exited { id: event_id, .. }) if event_id == id => {
                    // Best effort: `DELETE` may remove the terminal right after
                    // the exit event, in which case the buffer is already gone.
                    let _ = flush(&manager, &id, &mut sink, &mut sent).await;
                    let _ = send_close(&mut sink, 4404, "session exited").await;
                    return;
                }
                Ok(PtyEvent::Output { .. } | PtyEvent::Exited { .. } | PtyEvent::Title { .. }) => {}
                Err(RecvError::Lagged(_)) => {
                    // Slow subscriber: the replay buffer is the source of truth,
                    // so catch up from the last cursor instead of closing.
                    if !flush(&manager, &id, &mut sink, &mut sent).await {
                        return;
                    }
                }
                Err(RecvError::Closed) => break,
            },
            message = stream.next() => match message {
                Some(Ok(Message::Text(text))) => {
                    let _ = manager.write(&id, text.as_str().as_bytes());
                }
                Some(Ok(Message::Binary(data))) => {
                    if let Ok(text) = std::str::from_utf8(&data) {
                        let _ = manager.write(&id, text.as_bytes());
                    }
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => break,
            }
        }
    }
}

/// Send everything retained after `sent`, advancing it. Output events carry no
/// offset, so the replay buffer (not the event payload) is authoritative; this
/// also drops any bytes already covered by the handshake cursor.
async fn flush(
    manager: &PtyManager,
    id: &str,
    sink: &mut SplitSink<WebSocket, Message>,
    sent: &mut u64,
) -> bool {
    let Ok(output) = manager.replay(id, Some(*sent)) else {
        return true;
    };
    if output.cursor > *sent {
        if send_bytes(sink, &output.bytes).await.is_err() {
            return false;
        }
        *sent = output.cursor;
    }
    true
}

async fn send_bytes(
    sink: &mut SplitSink<WebSocket, Message>,
    bytes: &[u8],
) -> Result<(), axum::Error> {
    for chunk in bytes.chunks(REPLAY_CHUNK) {
        sink.send(Message::Binary(Bytes::copy_from_slice(chunk)))
            .await?;
    }
    Ok(())
}

async fn send_meta(
    sink: &mut SplitSink<WebSocket, Message>,
    cursor: u64,
) -> Result<(), axum::Error> {
    let mut frame = Vec::with_capacity(48);
    frame.push(0);
    frame.extend_from_slice(json!({ "cursor": cursor }).to_string().as_bytes());
    sink.send(Message::Binary(frame.into())).await
}

async fn send_close(
    sink: &mut SplitSink<WebSocket, Message>,
    code: u16,
    reason: &str,
) -> Result<(), axum::Error> {
    sink.send(Message::Close(Some(CloseFrame {
        code,
        reason: reason.into(),
    })))
    .await
}

async fn close_socket(mut socket: WebSocket, code: u16, reason: &str) {
    let _ = socket
        .send(Message::Close(Some(CloseFrame {
            code,
            reason: reason.into(),
        })))
        .await;
}
