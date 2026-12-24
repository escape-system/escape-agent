//! Wire-level HTTP POST, JSON/SSE response decoding, and standalone GET event stream.

use std::sync::Arc;
use std::sync::Weak;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use tokio::sync::{Semaphore, mpsc};
use tokio::time::Instant;

use crate::error::{McpError, McpResult, RpcError};
use crate::protocol::{
    Message, Notification, Request, RequestId, Response, SseDecoder, codes, sse_message,
};

use super::{
    ERROR_BODY_BYTES, EVENT_STREAM_RESET_AFTER, HttpTransport, INBOUND_NOTIFICATION_CAPACITY,
    INBOUND_REQUEST_CAPACITY, InboundDispatcher, MAX_BODY_BYTES, MAX_INBOUND_REQUESTS,
    RESPONSE_TIMEOUT, StreamExit, lock,
};

impl HttpTransport {
    /// Sends one pre-serialized message and returns the raw response.
    pub(super) async fn post_raw(
        &self,
        body: Vec<u8>,
        timeout: Duration,
        expected: Option<&RequestId>,
    ) -> McpResult<Value> {
        let request = self
            .build(Method::POST)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body);
        let response = match tokio::time::timeout(timeout, request.send()).await {
            Err(_) => return Err(McpError::Timeout(timeout)),
            Ok(Err(error)) => {
                if error.is_timeout() {
                    return Err(McpError::Timeout(timeout));
                }
                return Err(McpError::Network(error.to_string()));
            }
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        let headers = response.headers().clone();
        self.record_session(&headers);
        if !status.is_success() {
            let body = self.read_capped(response, ERROR_BODY_BYTES).await?;
            return Err(self.send_failure(status, body, Some(&headers)));
        }
        if status == StatusCode::ACCEPTED || status == StatusCode::NO_CONTENT {
            return match expected {
                None => Ok(Value::Null),
                Some(_) => Err(McpError::Protocol(
                    "server accepted the request without a response".to_owned(),
                )),
            };
        }
        let content_type = headers
            .get(CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if content_type.contains("text/event-stream") {
            self.consume_sse(response, expected, timeout).await
        } else {
            let body = self.read_capped(response, MAX_BODY_BYTES).await?;
            self.consume_json(&body, expected)
        }
    }

    fn consume_json(&self, body: &str, expected: Option<&RequestId>) -> McpResult<Value> {
        if body.trim().is_empty() {
            return match expected {
                None => Ok(Value::Null),
                Some(_) => Err(McpError::Protocol("empty response body".to_owned())),
            };
        }
        let value: Value = serde_json::from_str(body)
            .map_err(|error| McpError::Protocol(format!("invalid JSON response: {error}")))?;
        let messages: Vec<Value> = match value {
            Value::Array(items) => items,
            value => vec![value],
        };
        let mut result = None;
        for value in messages {
            let message = Message::from_value(value)?;
            if let Some(found) = self.handle_inbound(message, expected)
                && result.is_none()
            {
                result = Some(found);
            }
        }
        match (result, expected) {
            (Some(Ok(value)), _) => Ok(value),
            (Some(Err(error)), _) => Err(error),
            (None, None) => Ok(Value::Null),
            (None, Some(id)) => Err(McpError::Protocol(format!(
                "no JSON-RPC response for request {id}"
            ))),
        }
    }

    async fn consume_sse(
        &self,
        response: reqwest::Response,
        expected: Option<&RequestId>,
        timeout: Duration,
    ) -> McpResult<Value> {
        let deadline = Instant::now() + timeout;
        let mut decoder = SseDecoder::new();
        let mut stream = response.bytes_stream();
        let mut result: Option<McpResult<Value>> = None;
        loop {
            if result.is_some() {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout));
            }
            let chunk = match tokio::time::timeout(remaining, stream.next()).await {
                Err(_) => return Err(McpError::Timeout(timeout)),
                Ok(None) => break,
                Ok(Some(Err(error))) => return Err(McpError::Network(error.to_string())),
                Ok(Some(Ok(chunk))) => chunk,
            };
            for event in decoder.feed(&chunk) {
                if let Some(id) = event.id.as_deref() {
                    self.record_event_id(id, false);
                }
                if event.data.trim().is_empty() {
                    continue;
                }
                let message = match sse_message(&event) {
                    Ok(message) => message,
                    Err(error) => {
                        if let Some(handler) = self.handler() {
                            handler.on_error(error.to_string());
                        }
                        continue;
                    }
                };
                if let Some(found) = self.handle_inbound(message, expected)
                    && result.is_none()
                {
                    result = Some(found);
                }
            }
        }
        match (result, expected) {
            (Some(Ok(value)), _) => Ok(value),
            (Some(Err(error)), _) => Err(error),
            (None, None) => Ok(Value::Null),
            (None, Some(id)) => Err(McpError::Protocol(format!(
                "SSE stream ended without a response for request {id}"
            ))),
        }
    }

    fn record_event_id(&self, id: &str, from_get_stream: bool) {
        if id.is_empty() {
            return;
        }
        let mut slot = lock(&self.last_event_id);
        let should_update = match slot.as_deref() {
            None => true,
            Some(current) => match (current.parse::<u128>(), id.parse::<u128>()) {
                (Ok(current_num), Ok(new_num)) => new_num > current_num,
                _ => from_get_stream,
            },
        };
        if should_update {
            *slot = Some(id.to_owned());
        }
    }

    fn inbound_dispatcher(&self) -> Option<InboundDispatcher> {
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        let mut slot = lock(&self.inbound);
        if self.closed.load(Ordering::SeqCst) {
            return None;
        }
        if let Some(dispatcher) = slot.as_ref() {
            return Some(dispatcher.clone());
        }
        let weak = lock(&self.self_ref).clone();
        let (notif_tx, notif_rx) = mpsc::channel(INBOUND_NOTIFICATION_CAPACITY);
        let (req_tx, req_rx) = mpsc::channel(INBOUND_REQUEST_CAPACITY);
        tokio::spawn(notification_loop(weak.clone(), notif_rx));
        tokio::spawn(request_dispatcher(weak, req_rx));
        let dispatcher = InboundDispatcher { notif_tx, req_tx };
        *slot = Some(dispatcher.clone());
        Some(dispatcher)
    }

    /// Handles one inbound message; returns a typed result when it answered
    /// `expected`. Notifications and server requests are dispatched through the
    /// bounded background queues so readers never head-of-line block.
    fn handle_inbound(
        &self,
        message: Message,
        expected: Option<&RequestId>,
    ) -> Option<McpResult<Value>> {
        match message {
            Message::Response(response) => {
                if expected != Some(&response.id) {
                    tracing::debug!(server = %self.server, id = %response.id, "unmatched MCP response");
                    return None;
                }
                let result = match (response.result, response.error) {
                    (_, Some(error)) => Err(McpError::Rpc(error)),
                    (Some(result), None) => Ok(result),
                    (None, None) => Err(McpError::Protocol(
                        "response has neither result nor error".to_owned(),
                    )),
                };
                Some(result)
            }
            Message::Notification(notification) => {
                if let Some(dispatcher) = self.inbound_dispatcher()
                    && let Err(mpsc::error::TrySendError::Full(_)) =
                        dispatcher.notif_tx.try_send(notification)
                {
                    let message = "dropping MCP notification: inbound queue full";
                    tracing::warn!(server = %self.server, "{message}");
                    if let Some(handler) = self.handler() {
                        handler.on_error(message.to_owned());
                    }
                }
                None
            }
            Message::Request(request) => {
                if let Some(dispatcher) = self.inbound_dispatcher()
                    && let Err(mpsc::error::TrySendError::Full(request)) =
                        dispatcher.req_tx.try_send(request)
                {
                    let message = "dropping MCP server request: inbound queue full";
                    tracing::warn!(server = %self.server, id = %request.id, "{message}");
                    if let Some(handler) = self.handler() {
                        handler.on_error(message.to_owned());
                    }
                }
                None
            }
        }
    }

    /// Posts a notification or server-request response without parsing the reply body.
    pub(super) async fn post_one_way(&self, message: Message) -> McpResult<()> {
        self.post_one_way_timeout(message, RESPONSE_TIMEOUT).await
    }

    /// Posts a notification or server-request response bounded by `timeout`.
    pub(super) async fn post_one_way_timeout(
        &self,
        message: Message,
        timeout: Duration,
    ) -> McpResult<()> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(McpError::Closed);
        }
        let body = message.to_line()?;
        let deadline = Instant::now() + timeout;
        let request = self
            .build(Method::POST)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body);
        let response = tokio::time::timeout(timeout, request.send())
            .await
            .map_err(|_| McpError::Timeout(timeout))?
            .map_err(|error| McpError::Network(error.to_string()))?;
        let status = response.status();
        let headers = response.headers().clone();
        self.record_session(&headers);
        if status.is_success() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if !remaining.is_zero() {
                let _ =
                    tokio::time::timeout(remaining, self.read_capped(response, ERROR_BODY_BYTES))
                        .await;
            }
            Ok(())
        } else {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(McpError::Timeout(timeout));
            }
            let body =
                tokio::time::timeout(remaining, self.read_capped(response, ERROR_BODY_BYTES))
                    .await
                    .map_err(|_| McpError::Timeout(timeout))??;
            Err(self.send_failure(status, body, Some(&headers)))
        }
    }

    pub(super) async fn event_stream(&self) -> McpResult<StreamExit> {
        let mut closed_rx = self.closed_tx.subscribe();
        if *closed_rx.borrow() {
            return Ok(StreamExit::Shutdown);
        }
        let mut request = self.build(Method::GET).header(ACCEPT, "text/event-stream");
        if let Some(last) = lock(&self.last_event_id).clone() {
            request = request.header("Last-Event-ID", last);
        }
        let response = tokio::select! {
            biased;
            _ = closed_rx.changed() => return Ok(StreamExit::Shutdown),
            result = request.send() => result.map_err(|error| McpError::Network(error.to_string()))?,
        };
        if *closed_rx.borrow() {
            return Ok(StreamExit::Shutdown);
        }
        let status = response.status();
        let headers = response.headers().clone();
        self.record_session(&headers);
        if status == StatusCode::METHOD_NOT_ALLOWED || status == StatusCode::NOT_IMPLEMENTED {
            // Server has no standalone stream; notifications arrive on POSTs.
            self.stream_unsupported.store(true, Ordering::Release);
            return Ok(StreamExit::Unsupported);
        }
        if status == StatusCode::NOT_FOUND {
            return Err(McpError::SessionExpired);
        }
        if !status.is_success() {
            let body = tokio::select! {
                biased;
                _ = closed_rx.changed() => return Ok(StreamExit::Shutdown),
                result = self.read_capped(response, ERROR_BODY_BYTES) => result?,
            };
            return Err(self.send_failure(status, body, Some(&headers)));
        }
        let started_at = Instant::now();
        let mut received_event = false;
        let mut decoder = SseDecoder::new();
        let mut stream = response.bytes_stream();
        loop {
            let next_chunk = tokio::select! {
                biased;
                _ = closed_rx.changed() => return Ok(StreamExit::Shutdown),
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = next_chunk else {
                break;
            };
            if self.closed.load(Ordering::SeqCst) {
                return Ok(StreamExit::Shutdown);
            }
            let chunk = chunk.map_err(|error| McpError::Network(error.to_string()))?;
            for event in decoder.feed(&chunk) {
                if let Some(id) = event.id.as_deref() {
                    self.record_event_id(id, true);
                }
                if event.data.trim().is_empty() {
                    continue;
                }
                received_event = true;
                match sse_message(&event) {
                    Ok(message) => {
                        let _ = self.handle_inbound(message, None);
                    }
                    Err(error) => {
                        if let Some(handler) = self.handler() {
                            handler.on_error(error.to_string());
                        }
                    }
                }
            }
        }
        let made_progress = received_event || started_at.elapsed() >= EVENT_STREAM_RESET_AFTER;
        Ok(StreamExit::Eof { made_progress })
    }
}

async fn notification_loop(transport: Weak<HttpTransport>, mut rx: mpsc::Receiver<Notification>) {
    while let Some(notification) = rx.recv().await {
        let Some(transport) = transport.upgrade() else {
            break;
        };
        if transport.closed.load(Ordering::SeqCst) {
            break;
        }
        if let Some(handler) = transport.handler() {
            handler
                .on_notification(&notification.method, notification.params)
                .await;
        }
    }
}

async fn request_dispatcher(transport: Weak<HttpTransport>, mut rx: mpsc::Receiver<Request>) {
    let permits = Arc::new(Semaphore::new(MAX_INBOUND_REQUESTS));
    while let Some(request) = rx.recv().await {
        let Ok(permit) = permits.clone().acquire_owned().await else {
            break;
        };
        let Some(transport) = transport.upgrade() else {
            break;
        };
        if transport.closed.load(Ordering::SeqCst) {
            break;
        }
        tokio::spawn(async move {
            let _permit = permit;
            let result = match transport.handler() {
                Some(handler) => handler.on_request(&request.method, request.params).await,
                None => Err(RpcError {
                    code: codes::METHOD_NOT_FOUND,
                    message: format!("unsupported method: {}", request.method),
                    data: None,
                }),
            };
            if transport.closed.load(Ordering::SeqCst) {
                return;
            }
            let response = match result {
                Ok(result) => Response::success(request.id, result),
                Err(error) => Response::failure(request.id, error),
            };
            if let Err(error) = transport.post_one_way(Message::Response(response)).await {
                tracing::warn!(server = %transport.server, %error, "failed to answer MCP server request");
            }
        });
    }
}
