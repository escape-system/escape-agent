use escape_store::{Delivery, NewInbox};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use escape_types::{MessageId, now_millis};
use serde_json::{Map, Value, json};

use crate::runtime::Runtime;

use super::parse::{optional_str, store_error};

pub(super) struct CompactContextTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for CompactContextTool {
    fn name(&self) -> &'static str {
        "compact_context"
    }

    fn description(&self) -> &'static str {
        "Request a context compaction at the next boundary. The summary replaces older history; stable boxes survive and temporary ones expire. Never compacts inside the current tool call."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "note": {
                    "type": "string",
                    "description": "Optional reason recorded with the request."
                }
            }
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        // Coalescing: one pending `compaction` row per session. A second
        // request returns the row already queued instead of stacking another,
        // so `/compact` + this tool + an observer repair never run twice.
        let pending = self
            .runtime
            .inner
            .config
            .store
            .list_inbox(&ctx.session_id)
            .await
            .map_err(|error| store_error(&error))?
            .into_iter()
            .find(|item| item.get("type").and_then(Value::as_str) == Some("compaction"));
        if let Some(item) = pending {
            let inbox_id = item
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            return Ok(ToolResult::text(format!(
                "Compaction already queued as `{inbox_id}`; it runs at the next turn boundary, \
                 after this turn ends. Coalesced with the pending request."
            ))
            .with_metadata(json!({ "inboxID": inbox_id, "coalesced": true })));
        }
        let mut payload = Map::new();
        payload.insert("time".to_owned(), json!({ "created": now_millis() }));
        payload.insert("status".to_owned(), Value::String("pending".to_owned()));
        payload.insert("reason".to_owned(), Value::String("manual".to_owned()));
        if let Some(note) = optional_str(&input, "note") {
            payload.insert("note".to_owned(), Value::String(note));
        }
        let item = self
            .runtime
            .enqueue_and_emit(NewInbox {
                id: MessageId::new().into_inner(),
                session_id: ctx.session_id.clone(),
                kind: "compaction".to_owned(),
                payload: Value::Object(payload),
                delivery: Delivery::Queue,
            })
            .await
            .map_err(|error| ToolError::new(format!("could not schedule compaction: {error}")))?;
        let inbox_id = item
            .get("id")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        self.runtime
            .notify_local(&ctx.session_id)
            .await
            .map_err(|error| {
                ToolError::new(format!(
                    "compaction was enqueued as {inbox_id} but the actor could not be woken: {error}"
                ))
            })?;
        Ok(ToolResult::text(format!(
            "Compaction queued as `{inbox_id}`; it runs at the next turn boundary, after this turn \
             ends, so no summary exists yet. Stable boxes survive and temporary boxes expire."
        ))
        .with_metadata(json!({ "inboxID": inbox_id })))
    }
}
