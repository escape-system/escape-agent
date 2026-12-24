//! `notify` action for the `job` tool: peer note delivery through the conveyor.

use std::time::Duration;

use escape_store::{Delivery, NewInbox};
use escape_subagents::{BudgetError, Policy};
use escape_tools::{ToolContext, ToolError, ToolResult, util};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::subagent::settings::settings_for_session;
use crate::subagent::tree::{load_info, load_node, load_tree, runtime_error};

use super::JobTool;
use super::helpers::ok_json;

impl JobTool {
    pub(super) async fn notify(
        &self,
        ctx: &ToolContext,
        input: &Value,
    ) -> Result<ToolResult, ToolError> {
        let session_id = util::required_string(input, "session_id")?;
        let text = util::required_string(input, "text")?;
        if text.trim().is_empty() {
            return Err(ToolError::new(
                "Invalid arguments: `text` must not be empty",
            ));
        }
        self.ensure_session_in_tree(&ctx.session_id, &session_id)
            .await?;
        let settings = settings_for_session(&self.runtime, &ctx.session_id).await;
        let from_node = load_node(&self.runtime, &ctx.session_id).await?;
        if let Some(coord) = from_node.coordinator_id.as_deref()
            && from_node.parent_id.as_deref() == Some(session_id.as_str())
            && session_id != coord
            && let Ok(Some(coord_row)) = self.runtime.inner.config.store.get_session(coord).await
            && coord_row.pointer("/time/archived").is_none()
            && !self
                .runtime
                .inner
                .config
                .store
                .session_node(coord)
                .await
                .ok()
                .flatten()
                .is_some_and(|node| matches!(node.status.as_str(), "failed" | "interrupted"))
        {
            return Err(ToolError::new(format!(
                "SiblingScopeError: workers managed by coordinator {coord} must report to {coord} instead of messaging parent session {session_id} directly"
            )));
        }
        let to_node = load_node(&self.runtime, &session_id).await?;
        let to_info = load_info(&self.runtime, &session_id).await?;
        let tree = load_tree(&self.runtime, &[ctx.session_id.clone(), session_id.clone()]).await?;
        let directory = ctx.directory.to_string_lossy().into_owned();
        crate::subagent::rules::check_foreman_direct(
            &self.runtime,
            &ctx.session_id,
            &directory,
            "job",
            "SiblingScopeError",
            &from_node,
            &to_node,
        )
        .await?;
        if let Err(error) =
            Policy::new(settings.limits.clone()).can_message(&from_node, &to_node, &tree)
        {
            return Err(crate::subagent::rules::message_denial(
                &self.runtime,
                &ctx.session_id,
                &directory,
                "job",
                error,
                &session_id,
            )
            .await);
        }

        loop {
            let result = {
                let mut state = self.runtime.inner.subagents.lock().expect("subagent state");
                state
                    .sibling_budget(&ctx.session_id, &settings.limits)
                    .try_message(escape_types::now_millis())
            };
            match result {
                Ok(()) => break,
                Err(
                    ref error @ BudgetError::RateLimited {
                        retry_after_ms,
                        max_per_minute,
                        ..
                    },
                ) if max_per_minute > 0 && retry_after_ms > 0 && retry_after_ms <= 15_000 => {
                    let wait_ms = u64::try_from(retry_after_ms.saturating_add(25)).unwrap_or(25);
                    let wait = Duration::from_millis(wait_ms);
                    if let Some(cancel) = &ctx.cancel {
                        tokio::select! {
                            () = cancel.cancelled() => return Err(ToolError::new(format!("BudgetError: {error}"))),
                            () = tokio::time::sleep(wait) => {}
                        }
                    } else {
                        tokio::time::sleep(wait).await;
                    }
                }
                Err(error) => return Err(ToolError::new(format!("BudgetError: {error}"))),
            }
        }

        let message_id = MessageId::new().into_inner();
        let metadata = json!({
            "source": "peer",
            "from": ctx.session_id,
            "agent": from_node.agent,
            "kind": "note",
            "messageID": message_id,
            "via": "job_notify",
        });
        self.runtime
            .enqueue_materialized(NewInbox {
                id: message_id.clone(),
                session_id: session_id.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": text,
                    "kind": "note",
                    "from": ctx.session_id,
                    "agent": from_node.agent,
                    "sender_session_id": ctx.session_id,
                    "sender_agent": from_node.agent,
                    "metadata": metadata,
                }),
                delivery: Delivery::Steer,
            })
            .await
            .map_err(|error| runtime_error(&error))?;
        self.runtime
            .emit(
                &session_id,
                &to_info.location.directory,
                crate::subagent::protocol::SubagentPeerMessage {
                    session_id: session_id.clone(),
                    from: ctx.session_id.clone(),
                    agent: from_node.agent.clone(),
                    kind: "note".to_owned(),
                    text: text.clone(),
                    request_reply: false,
                    message_id: message_id.clone(),
                },
            )
            .await
            .map_err(|error| runtime_error(&error))?;
        let _ = self.runtime.cancel_pending_retry(&session_id).await;
        self.runtime
            .notify(&session_id)
            .await
            .map_err(|error| runtime_error(&error))?;
        Ok(ok_json(
            json!({ "sessionID": session_id, "messageID": message_id }),
        ))
    }
}
