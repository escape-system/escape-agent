//! Preformatted SSE responses with zero-churn keep-alive cadence.
//!
//! Events are encoded once into a complete wire frame on their
//! [`escape_types::EventEnvelope`] and shared across subscribers as [`Bytes`].
//! Unlike resetting the Tokio timer wheel on every event (hundreds of times
//! per second while streaming), this tracks `last_activity` and only re-arms
//! the sleep timer when it actually wakes.

use std::convert::Infallible;
use std::pin::Pin;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::header::{CACHE_CONTROL, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS};
use axum::http::{HeaderName, HeaderValue};
use axum::response::Response;
use futures_util::StreamExt;
use futures_util::stream::Stream;
use serde::Serialize;
use tokio::time::{Instant, Sleep};

/// One complete SSE frame ready for the response body.
pub type Frame = Result<Bytes, Infallible>;

/// Interval between `: heartbeat` comments while a stream is idle.
pub const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

const HEARTBEAT_FRAME: &[u8] = b": heartbeat\n\n";

/// Encode one JSON payload as a complete `data: <compact json>\n\n` SSE frame.
///
/// # Panics
///
/// Panics only if `value` cannot be serialized, which cannot happen for the
/// `serde_json::Value` payloads and marker structs built by this crate.
#[must_use]
pub fn data_frame<T: Serialize + ?Sized>(value: &T) -> Bytes {
    let json = serde_json::to_vec(value).expect("SSE frame payload is serializable");
    let mut frame = Vec::with_capacity(json.len() + 8);
    frame.extend_from_slice(b"data: ");
    frame.extend_from_slice(&json);
    frame.extend_from_slice(b"\n\n");
    Bytes::from(frame)
}

/// Build an SSE response from preformatted frames.
pub fn response<S>(stream: S) -> Response
where
    S: Stream<Item = Frame> + Send + 'static,
{
    let body = Body::from_stream(with_heartbeat(stream));
    let mut response = Response::new(body);
    let headers = response.headers_mut();
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("text/event-stream"));
    headers.insert(
        CACHE_CONTROL,
        HeaderValue::from_static("no-cache, no-transform"),
    );
    headers.insert(
        HeaderName::from_static("x-accel-buffering"),
        HeaderValue::from_static("no"),
    );
    headers.insert(X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    response
}

fn with_heartbeat<S>(stream: S) -> impl Stream<Item = Frame> + Send
where
    S: Stream<Item = Frame> + Send + 'static,
{
    with_heartbeat_interval(stream, HEARTBEAT_INTERVAL)
}

fn with_heartbeat_interval<S>(stream: S, interval: Duration) -> impl Stream<Item = Frame> + Send
where
    S: Stream<Item = Frame> + Send + 'static,
{
    struct State<S> {
        inner: Pin<Box<S>>,
        timer: Pin<Box<Sleep>>,
        interval: Duration,
        last_activity: Instant,
    }

    let now = Instant::now();
    let state = State {
        inner: Box::pin(stream),
        timer: Box::pin(tokio::time::sleep_until(now + interval)),
        interval,
        last_activity: now,
    };
    futures_util::stream::unfold(state, |mut state| async move {
        loop {
            let item = tokio::select! {
                biased;
                item = state.inner.next() => Some(item),
                () = state.timer.as_mut() => None,
            };
            match item {
                Some(Some(frame)) => {
                    // Only record timestamp; do NOT reset the Tokio timer wheel
                    // on every streaming token delta.
                    state.last_activity = Instant::now();
                    return Some((frame, state));
                }
                Some(None) => return None,
                None => {
                    let now = Instant::now();
                    let next_due = state.last_activity + state.interval;
                    if now < next_due {
                        state.timer.as_mut().reset(next_due);
                        continue;
                    }
                    state.last_activity = now;
                    state.timer.as_mut().reset(now + state.interval);
                    return Some((Ok(Bytes::from_static(HEARTBEAT_FRAME)), state));
                }
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use serde_json::json;

    #[test]
    fn data_frame_is_exact_wire_bytes() {
        let frame = data_frame(&json!({
            "type": "log.synced",
            "aggregateID": "ses_1",
            "seq": 2,
        }));
        assert_eq!(
            frame.as_ref(),
            b"data: {\"type\":\"log.synced\",\"aggregateID\":\"ses_1\",\"seq\":2}\n\n"
        );
    }

    #[tokio::test]
    async fn response_sets_exact_headers() {
        let response = response(futures_util::stream::pending::<Frame>());
        assert_eq!(
            response.headers().get(CONTENT_TYPE).unwrap(),
            "text/event-stream"
        );
        assert_eq!(
            response.headers().get(CACHE_CONTROL).unwrap(),
            "no-cache, no-transform"
        );
        assert_eq!(response.headers().get("x-accel-buffering").unwrap(), "no");
        assert_eq!(
            response.headers().get(X_CONTENT_TYPE_OPTIONS).unwrap(),
            "nosniff"
        );
    }

    #[tokio::test]
    async fn response_forwards_frames_and_ends_with_the_stream() {
        let stream =
            futures_util::stream::iter(vec![Ok(Bytes::from_static(b"data: {\"a\":1}\n\n"))]);
        let mut body = response(stream).into_body();
        let frame = body.frame().await.unwrap().unwrap().into_data().unwrap();
        assert_eq!(frame.as_ref(), b"data: {\"a\":1}\n\n");
        assert!(body.frame().await.is_none());
    }

    #[tokio::test]
    async fn idle_stream_emits_heartbeat_comment_on_cadence() {
        let stream = with_heartbeat_interval(
            futures_util::stream::pending::<Frame>(),
            Duration::from_millis(10),
        );
        let mut body = Body::from_stream(stream);
        for _ in 0..2 {
            let frame = tokio::time::timeout(Duration::from_secs(2), body.frame())
                .await
                .expect("heartbeat timed out")
                .expect("body ended")
                .expect("frame")
                .into_data()
                .expect("data frame");
            assert_eq!(frame.as_ref(), b": heartbeat\n\n");
        }
    }
}
