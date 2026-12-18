//! Shared helpers for the detach tests: a delivery-wait tool, tool-result text
//! matching and a synthetic-message waiter.

use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_llm::{ContentPart, LlmRequest};
use escape_store::Store;
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use serde_json::{Value, json};

use crate::support::*;

pub(super) struct WaitForDelivery {
    pub(super) store: Arc<Store>,
    pub(super) needle: String,
}

#[async_trait::async_trait]
impl Tool for WaitForDelivery {
    fn name(&self) -> &'static str {
        "wait_for_delivery"
    }

    fn description(&self) -> &'static str {
        "Test-only: blocks until a pending inbox row contains the needle."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {},
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, _input: Value) -> Result<ToolResult, ToolError> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let items = self
                .store
                .list_inbox(&ctx.session_id)
                .await
                .map_err(|error| ToolError::new(error.to_string()))?;
            let found = items.iter().any(|item| {
                item.pointer("/payload/text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| text.contains(&self.needle))
            });
            if found {
                return Ok(ToolResult::text("delivery pending"));
            }
            if Instant::now() >= deadline {
                return Err(ToolError::new(format!(
                    "timed out waiting for an inbox row containing {:?}",
                    self.needle
                )));
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

/// Tool results are [`ContentPart::ToolResult`], so [`contains_text`] cannot see
/// them; the detach contract is about what the tool told the model.
pub(super) fn contains_any_text(request: &LlmRequest, needle: &str) -> bool {
    request.messages.iter().any(|message| {
        message.content.iter().any(|part| match part {
            ContentPart::Text { text } => text.contains(needle),
            ContentPart::ToolResult { content, .. } => content.contains(needle),
            _ => false,
        })
    })
}

impl Harness {
    /// Poll the parent transcript for the first synthetic message containing
    /// `needle`, so no assertion depends on scheduling luck.
    pub(super) async fn wait_for_synthetic(&self, needle: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(15);
        loop {
            let messages = self.messages().await;
            let found = of_type(&messages, "synthetic")
                .into_iter()
                .find(|message| message_text(message).contains(needle))
                .cloned();
            if let Some(found) = found {
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "no synthetic message containing {needle:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}
