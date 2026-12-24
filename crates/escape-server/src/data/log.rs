//! `GET /api/session/:sid/log` — the only resumable SSE stream.
//!
//! The subscription is established before the historical read. Historical rows
//! stream one batch at a time (low TTFB, bounded memory) instead of buffering
//! the entire history into a `Vec` first, followed by a `log.synced` marker.
//! When `follow=true`, broadcast lag closes the stream cleanly (never silently
//! dropping durable events), and `Last-Event-ID` is honored when `?after=` is
//! omitted.

use std::convert::Infallible;

use axum::body::Bytes;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use escape_types::ApiError;
use futures_util::StreamExt;
use futures_util::stream::{self, BoxStream};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::AppState;
use crate::data::events::from_stored;
use crate::data::{query_error, require_store, session_not_found};
use crate::error::ErrorResponse;
use crate::sse::{self, Frame};

const BATCH_LIMIT: usize = 500;

/// `GET /api/session/:sid/log`
#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LogParams {
    after: Option<String>,
    follow: Option<bool>,
}

struct ReplayState {
    store: std::sync::Arc<escape_store::Store>,
    session_id: String,
    directory: String,
    after: i64,
    cursor: i64,
    pending: std::collections::VecDeque<Frame>,
    synced_sent: bool,
}

fn parse_after_seq(params: &LogParams, headers: &HeaderMap) -> Result<i64, ErrorResponse> {
    let raw_after = params
        .after
        .as_deref()
        .filter(|s| !s.is_empty())
        .or_else(|| {
            headers
                .get("last-event-id")
                .and_then(|v| v.to_str().ok())
                .filter(|s| !s.is_empty())
        });
    match raw_after {
        None => Ok(0),
        Some(raw) => raw.parse::<i64>().map_err(|_| {
            ErrorResponse::from(ApiError::new(
                400,
                "BadRequestError",
                format!("Invalid after sequence: {raw:?}"),
            ))
        }),
    }
}

/// Durable replay followed by live events for one session.
pub async fn stream(
    Path(session_id): Path<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LogParams>, QueryRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let after = parse_after_seq(&params, &headers)?;
    let follow = params.follow.unwrap_or(false);

    let store = require_store(&state)?;
    let session = store
        .get_session(&session_id)
        .await?
        .ok_or_else(|| session_not_found(&session_id))?;
    let directory = session
        .pointer("/location/directory")
        .and_then(Value::as_str)
        .map_or_else(
            || state.directory().to_string_lossy().into_owned(),
            str::to_owned,
        );

    // Subscribe before reading so a commit during replay is not lost.
    let receiver = state.bus().subscribe();

    let initial = ReplayState {
        store: std::sync::Arc::clone(store),
        session_id: session_id.clone(),
        directory,
        after,
        cursor: after,
        pending: std::collections::VecDeque::new(),
        synced_sent: false,
    };

    let replay = stream::unfold(initial, |mut st| async move {
        loop {
            if let Some(frame) = st.pending.pop_front() {
                return Some((frame, st));
            }
            if st.synced_sent {
                return None;
            }
            match st
                .store
                .events_after(&st.session_id, st.cursor, BATCH_LIMIT)
                .await
            {
                Ok(batch) if !batch.is_empty() => {
                    let count = batch.len();
                    if let Some(last) = batch.last() {
                        st.cursor = last.seq;
                    }
                    for event in batch {
                        let envelope = from_stored(event, &st.directory);
                        st.pending.push_back(Ok(envelope.sse_frame().clone()));
                    }
                    if count < BATCH_LIMIT {
                        let marker = if st.cursor == 0 && st.after == 0 {
                            json!({ "type": "log.synced", "aggregateID": st.session_id })
                        } else {
                            json!({ "type": "log.synced", "aggregateID": st.session_id, "seq": st.cursor })
                        };
                        st.pending.push_back(Ok(sse::data_frame(&marker)));
                        st.synced_sent = true;
                    }
                }
                Ok(_) => {
                    let marker = if st.cursor == 0 && st.after == 0 {
                        json!({ "type": "log.synced", "aggregateID": st.session_id })
                    } else {
                        json!({ "type": "log.synced", "aggregateID": st.session_id, "seq": st.cursor })
                    };
                    st.synced_sent = true;
                    return Some((Ok(sse::data_frame(&marker)), st));
                }
                Err(_) => {
                    return None;
                }
            }
        }
    });

    let live: BoxStream<'static, Frame> = if follow {
        live_follow_stream(receiver, after, session_id)
    } else {
        Box::pin(stream::empty())
    };

    Ok(sse::response(replay.chain(live)))
}

fn live_follow_stream(
    receiver: tokio::sync::broadcast::Receiver<std::sync::Arc<escape_types::EventEnvelope>>,
    after: i64,
    filter_session: String,
) -> BoxStream<'static, Frame> {
    Box::pin(stream::unfold(
        (receiver, after, filter_session, false),
        |(mut rx, mut live_cursor, filter_session, done)| async move {
            if done {
                return None;
            }
            loop {
                match rx.recv().await {
                    Ok(event) => {
                        let Some(durable) = event.durable.as_ref() else {
                            continue;
                        };
                        if durable.aggregate_id != filter_session || durable.seq <= live_cursor {
                            continue;
                        }
                        live_cursor = durable.seq;
                        let frame = event.sse_frame().clone();
                        return Some((
                            Ok::<Bytes, Infallible>(frame),
                            (rx, live_cursor, filter_session, false),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                        // Emit an explicit lag frame before closing so clients
                        // know to reconnect and replay from their cursor.
                        tracing::warn!(
                            session = %filter_session,
                            skipped,
                            "SSE /log subscriber lagged; closing stream"
                        );
                        let marker = json!({
                            "type": "server.lagged",
                            "aggregateID": filter_session,
                            "data": { "lagged": skipped },
                        });
                        return Some((
                            Ok::<Bytes, Infallible>(sse::data_frame(&marker)),
                            (rx, live_cursor, filter_session, true),
                        ));
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => return None,
                }
            }
        },
    ))
}
