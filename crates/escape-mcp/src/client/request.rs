//! MCP request correlation and cursor paging.

use std::collections::HashSet;
use std::sync::atomic::Ordering;
use std::time::Duration;

use serde_json::{Value, json};

use crate::error::{McpError, McpResult};

use super::McpClient;
use super::types::MAX_PAGES;

impl McpClient {
    /// Sends one request, reconnecting once when the HTTP session expired.
    pub(super) async fn request_recovering(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> McpResult<Value> {
        self.request_recovering_with_gen(method, params, timeout)
            .await
            .map(|(value, _)| value)
    }

    /// Sends one request and returns both its value and the transport generation
    /// that answered it.
    pub(super) async fn request_recovering_with_gen(
        &self,
        method: &str,
        params: Option<Value>,
        timeout: Duration,
    ) -> McpResult<(Value, u64)> {
        if self.inner.closed.load(Ordering::SeqCst) {
            return Err(McpError::NotConnected {
                server: self.inner.server.clone(),
                reason: "client is shut down".to_owned(),
            });
        }
        let (transport, generation) = self.inner.current_transport_and_generation();
        match transport.request(method, params.clone(), timeout).await {
            Err(McpError::SessionExpired) => {
                tracing::info!(server = %self.inner.server, "MCP session expired, reconnecting");
                self.reconnect(generation).await?;
                if self.inner.closed.load(Ordering::SeqCst) {
                    return Err(McpError::NotConnected {
                        server: self.inner.server.clone(),
                        reason: "client is shut down".to_owned(),
                    });
                }
                let (transport, generation) = self.inner.current_transport_and_generation();
                let value = transport.request(method, params, timeout).await?;
                Ok((value, generation))
            }
            Ok(value) => Ok((value, generation)),
            Err(error) => Err(error),
        }
    }

    pub(super) async fn list_pages_with_gen(
        &self,
        method: &str,
        key: &str,
    ) -> McpResult<(Vec<Value>, u64)> {
        let timeout = self.inner.timeouts.catalog();
        let mut items = Vec::new();
        let mut cursor: Option<String> = None;
        let mut seen = HashSet::new();
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(cursor) => json!({"cursor": cursor}),
                None => json!({}),
            };
            let (result, page_gen) = self
                .request_recovering_with_gen(method, Some(params), timeout)
                .await?;
            let page = result
                .get(key)
                .and_then(Value::as_array)
                .ok_or_else(|| McpError::Protocol(format!("{method} result has no {key} array")))?;
            items.extend(page.iter().cloned());
            cursor = result
                .get("nextCursor")
                .and_then(Value::as_str)
                .filter(|cursor| !cursor.is_empty())
                .map(str::to_owned);
            if let Some(next) = &cursor
                && !seen.insert(next.clone())
            {
                return Err(McpError::Protocol(format!(
                    "{method} pagination repeated a cursor"
                )));
            }
            if cursor.is_none() {
                return Ok((items, page_gen));
            }
        }
        Err(McpError::Protocol(format!(
            "{method} exceeded {MAX_PAGES} pages"
        )))
    }
}
