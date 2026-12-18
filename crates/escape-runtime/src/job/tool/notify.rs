//! `notify` action for the `job` tool: peer note delivery through the conveyor.

use escape_store::{Delivery, NewInbox};
use escape_subagents::Policy;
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
        if let Err(error) = Policy::new(settings.limits).can_message(&from_node, &to_node, &tree) {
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

        let message_id = MessageId::new().into_inner();
        let metadata = json!({
            "source": "peer",
            "from": ctx.session_id,
            "agent": from_node.agent,
            "kind": "note",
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
            .notify(&session_id)
            .await
            .map_err(|error| runtime_error(&error))?;
        let _ = to_info;
        Ok(ok_json(
            json!({ "sessionID": session_id, "messageID": message_id }),
        ))
    }
}
