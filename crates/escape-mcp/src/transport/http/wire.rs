//! Wire-level HTTP POST, JSON/SSE response decoding, and standalone GET event stream.

use std::sync::atomic::Ordering;
use std::time::Duration;

use futures_util::StreamExt;
use reqwest::header::{ACCEPT, CONTENT_TYPE};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use tokio::time::Instant;

use crate::error::{McpError, McpResult, RpcError};
use crate::protocol::{Message, RequestId, Response, SseDecoder, codes, sse_message};

use super::{ERROR_BODY_BYTES, HttpTransport, MAX_BODY_BYTES, RESPONSE_TIMEOUT, lock};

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
            self.consume_json(&body, expected).await
        }
    }

    async fn consume_json(&self, body: &str, expected: Option<&RequestId>) -> McpResult<Value> {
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
            if let Some(found) = self.handle_inbound(message, expected).await? {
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
                if let Some(id) = event.id.as_deref()
                    && !id.is_empty()
                {
                    *lock(&self.last_event_id) = Some(id.to_owned());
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
                if let Some(found) = self.handle_inbound(message, expected).await? {
                    result = Some(found);
                    break;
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

    /// Handles one inbound message; returns a typed result when it answered
    /// `expected`.
    async fn handle_inbound(
        &self,
        message: Message,
        expected: Option<&RequestId>,
    ) -> McpResult<Option<McpResult<Value>>> {
        match message {
            Message::Response(response) => {
                if expected != Some(&response.id) {
                    tracing::debug!(server = %self.server, id = %response.id, "unmatched MCP response");
                    return Ok(None);
                }
                let result = match (response.result, response.error) {
                    (_, Some(error)) => Err(McpError::Rpc(error)),
                    (Some(result), None) => Ok(result),
                    (None, None) => Err(McpError::Protocol(
                        "response has neither result nor error".to_owned(),
                    )),
                };
                Ok(Some(result))
            }
            Message::Notification(notification) => {
                if let Some(handler) = self.handler() {
                    handler
                        .on_notification(&notification.method, notification.params)
                        .await;
                }
                Ok(None)
            }
            Message::Request(request) => {
                let result = match self.handler() {
                    Some(handler) => handler.on_request(&request.method, request.params).await,
                    None => Err(RpcError {
                        code: codes::METHOD_NOT_FOUND,
                        message: format!("unsupported method: {}", request.method),
                        data: None,
                    }),
                };
                let response = match result {
                    Ok(result) => Response::success(request.id, result),
                    Err(error) => Response::failure(request.id, error),
                };
                if let Err(error) = self.post_one_way(Message::Response(response)).await {
                    tracing::warn!(server = %self.server, %error, "failed to answer MCP server request");
                }
                Ok(None)
            }
        }
    }

    /// Posts a notification or server-request response without parsing the reply body.
    pub(super) async fn post_one_way(&self, message: Message) -> McpResult<()> {
        let body = message.to_line()?;
        let request = self
            .build(Method::POST)
            .header(CONTENT_TYPE, "application/json")
            .header(ACCEPT, "application/json, text/event-stream")
            .body(body);
        let response = tokio::time::timeout(RESPONSE_TIMEOUT, request.send())
            .await
            .map_err(|_| McpError::Timeout(RESPONSE_TIMEOUT))?
            .map_err(|error| McpError::Network(error.to_string()))?;
        let status = response.status();
        self.record_session(response.headers());
        if status.is_success() {
            let _ = tokio::time::timeout(
                RESPONSE_TIMEOUT,
                self.read_capped(response, ERROR_BODY_BYTES),
            )
            .await;
            Ok(())
        } else {
            let body = tokio::time::timeout(
                RESPONSE_TIMEOUT,
                self.read_capped(response, ERROR_BODY_BYTES),
            )
            .await
            .map_err(|_| McpError::Timeout(RESPONSE_TIMEOUT))??;
            Err(self.send_failure(status, body, None))
        }
    }

    pub(super) async fn event_stream(&self) -> McpResult<()> {
        let mut request = self.build(Method::GET).header(ACCEPT, "text/event-stream");
        if let Some(last) = lock(&self.last_event_id).clone() {
            request = request.header("Last-Event-ID", last);
        }
        let response = request
            .send()
            .await
            .map_err(|error| McpError::Network(error.to_string()))?;
        let status = response.status();
        self.record_session(response.headers());
        if status == StatusCode::METHOD_NOT_ALLOWED || status == StatusCode::NOT_IMPLEMENTED {
            // Server has no standalone stream; notifications arrive on POSTs.
            self.stream_unsupported.store(true, Ordering::Release);
            return Ok(());
        }
        if status == StatusCode::NOT_FOUND {
            return Err(McpError::SessionExpired);
        }
        if !status.is_success() {
            let body = self.read_capped(response, ERROR_BODY_BYTES).await?;
            return Err(self.send_failure(status, body, None));
        }
        let mut decoder = SseDecoder::new();
        let mut stream = response.bytes_stream();
        loop {
            let next_chunk = tokio::select! {
                () = self.shutdown_notify.notified() => return Ok(()),
                chunk = stream.next() => chunk,
            };
            let Some(chunk) = next_chunk else {
                break;
            };
            if self.closed.load(Ordering::SeqCst) {
                return Ok(());
            }
            let chunk = chunk.map_err(|error| McpError::Network(error.to_string()))?;
            for event in decoder.feed(&chunk) {
                if let Some(id) = event.id.as_deref()
                    && !id.is_empty()
                {
                    *lock(&self.last_event_id) = Some(id.to_owned());
                }
                if event.data.trim().is_empty() {
                    continue;
                }
                match sse_message(&event) {
                    Ok(message) => {
                        let _ = self.handle_inbound(message, None).await?;
                    }
                    Err(error) => {
                        if let Some(handler) = self.handler() {
                            handler.on_error(error.to_string());
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
