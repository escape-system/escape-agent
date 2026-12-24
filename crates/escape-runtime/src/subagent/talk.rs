use std::time::Duration;

use escape_store::{Delivery, NewInbox};
use escape_subagents::{BudgetError, Policy};
use escape_tools::{Tool, ToolContext, ToolError, ToolResult};
use escape_types::MessageId;
use serde_json::{Value, json};

use crate::runtime::Runtime;

use super::protocol::SubagentPeerMessage;
use super::settings::settings_for_session;
use super::tree::{
    budget_error, load_info, load_node, load_tree, optional_bool, optional_str, required_str,
    runtime_error,
};

#[derive(Debug, Clone)]
pub(super) struct TalkTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for TalkTool {
    fn name(&self) -> &'static str {
        "talk"
    }

    fn description(&self) -> &'static str {
        "Send a peer note, question or answer to a sibling, parent, coordinator or child session. The target receives a <peer> block. To launch or continue a full wave of work on an existing child or coordinator with guaranteed result delivery, prefer `subagent(sessionID=...)`."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "to": { "type": "string", "description": "Target session id." },
                "kind": { "type": "string", "enum": ["note", "question", "answer"] },
                "text": { "type": "string" },
                "topic": { "type": "string", "enum": ["build", "test", "conveyor", "deploy", "verification", "job"], "description": "Required structured topic for organizer<->foreman conveyor work; ignored for other targets." },
                "request_reply": { "type": "boolean", "description": "Ask the target to answer when it replies." },
                "reply_to": { "type": "string", "description": "Message id of the peer message this one answers. Echoed into the row's metadata as `metadata.replyTo`, which the timeline uses to pair an answer with its question." }
            },
            "required": ["to", "kind", "text"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let runtime = &self.runtime;
        let caller = ctx.session_id.clone();
        let raw_kind = optional_str(&input, "kind");
        let text = optional_str(&input, "text")
            .or_else(|| optional_str(&input, "message"))
            .or_else(|| optional_str(&input, "content"))
            .ok_or_else(|| ToolError::new("InvalidToolInput: text is required"))?;
        let kind = match raw_kind.as_deref() {
            Some("question") => "question".to_owned(),
            Some("answer") => "answer".to_owned(),
            // Models frequently omit `kind` or pass `steer` / `message`; map them
            // to `note` (matching `session_write`) rather than burning a turn step.
            None | Some("note" | "steer" | "message" | "update") => "note".to_owned(),
            _ => {
                return Err(ToolError::new(
                    "InvalidToolInput: kind must be note, question or answer",
                ));
            }
        };
        let request_reply = optional_bool(&input, "request_reply").unwrap_or(false);
        let settings = settings_for_session(runtime, &caller).await;
        let from_node = load_node(runtime, &caller).await?;
        let from_info = load_info(runtime, &caller).await?;
        let team_coord = from_info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("coordinatorID"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let explicit_to = optional_str(&input, "to")
            .or_else(|| optional_str(&input, "session_id"))
            .or_else(|| optional_str(&input, "sessionID"))
            .or_else(|| optional_str(&input, "target"));
        let to = match explicit_to
            .or_else(|| team_coord.clone())
            .or_else(|| from_node.parent_id.clone())
        {
            Some(target) => target,
            None => required_str(&input, "to")?,
        };
        if let Some(coord) = team_coord.as_deref()
            && from_node.parent_id.as_deref() == Some(to.as_str())
            && to != coord
            && let Ok(Some(coord_row)) = runtime.inner.config.store.get_session(coord).await
            && coord_row.pointer("/time/archived").is_none()
            && !runtime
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
                "SiblingScopeError: workers managed by coordinator {coord} must report to {coord} via `talk` instead of messaging parent session {to} directly"
            )));
        }
        let to_node = load_node(runtime, &to).await?;
        let to_info = load_info(runtime, &to).await?;
        let tree = load_tree(runtime, &[caller.clone(), to.clone()]).await?;
        let directory = from_info.location.directory.clone();
        let reply_to = optional_str(&input, "reply_to");
        super::rules::check_foreman_direct_for_kind(
            runtime,
            &caller,
            &directory,
            "talk",
            "SiblingScopeError",
            &from_node,
            &to_node,
            Some(&kind),
            reply_to.as_deref(),
        )
        .await?;
        let topic = optional_str(&input, "topic");
        super::rules::check_conveyor_topic_for_kind(
            runtime,
            &caller,
            &directory,
            "talk",
            "SiblingScopeError",
            topic.as_deref(),
            &from_node,
            &to_node,
            Some(&kind),
            reply_to.as_deref(),
        )
        .await?;
        if let Err(error) = Policy::new(settings.limits.clone())
            .can_message_with_kind(&from_node, &to_node, &kind, &tree)
        {
            return Err(super::rules::message_denial(
                runtime, &caller, &directory, "talk", error, &to,
            )
            .await);
        }

        loop {
            let result = {
                let mut state = runtime.inner.subagents.lock().expect("subagent state");
                state
                    .sibling_budget(&caller, &settings.limits)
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
                            () = cancel.cancelled() => return Err(budget_error(error)),
                            () = tokio::time::sleep(wait) => {}
                        }
                    } else {
                        tokio::time::sleep(wait).await;
                    }
                }
                Err(error) => return Err(budget_error(&error)),
            }
        }

        let message_id = MessageId::new().into_inner();
        // Materialised at admission: the inbox doorbell and the `synthetic`
        // transcript row commit in one transaction, so the peer message is
        // already readable in history (with `metadata.delivered = false`) before
        // any turn promotes it.
        let mut metadata = json!({
            "source": "peer",
            "from": caller,
            "agent": from_node.agent,
            "kind": kind,
            "messageID": message_id,
        });
        if request_reply {
            metadata["requestReply"] = json!(true);
        }
        if let Some(reply_to) = &reply_to {
            // Caller-supplied correlation only: the answer names the question's
            // message id, and the timeline pairs the two. Absent means absent —
            // never `null` (optional fields are omitted).
            metadata["replyTo"] = json!(reply_to);
        }
        if let Some(topic) = &topic {
            metadata["topic"] = json!(topic);
        }
        let enqueued_ms = escape_types::now_millis();
        runtime
            .enqueue_materialized(NewInbox {
                id: message_id.clone(),
                session_id: to.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": text,
                    "kind": kind,
                    "from": caller,
                    "agent": from_node.agent,
                    "sender_session_id": caller,
                    "sender_agent": from_node.agent,
                    "request_reply": request_reply,
                    "metadata": metadata,
                }),
                delivery: Delivery::Steer,
            })
            .await
            .map_err(|error| runtime_error(&error))?;
        // The inbox row is durable; publish the ephemeral UI event before the
        // target is woken so a client sees the message before output starts.
        runtime
            .emit(
                &to,
                &to_info.location.directory,
                SubagentPeerMessage {
                    session_id: to.clone(),
                    from: caller.clone(),
                    agent: from_node.agent.clone(),
                    kind: kind.clone(),
                    text: text.clone(),
                    request_reply,
                    message_id: message_id.clone(),
                },
            )
            .await
            .map_err(|error| runtime_error(&error))?;
        let caller_owns_target = to_node.parent_id.as_deref() == Some(caller.as_str());
        let caller_coordinates_target = to_node.coordinator_id.as_deref() == Some(caller.as_str())
            || to_info
                .metadata
                .as_ref()
                .and_then(|meta| meta.get("coordinatorID"))
                .and_then(Value::as_str)
                == Some(caller.as_str());
        let is_sibling = from_node.parent_id.is_some()
            && from_node.parent_id == to_node.parent_id
            && !caller_owns_target
            && !caller_coordinates_target;
        let coordinator_reports_up = from_node.role == escape_subagents::Role::Coordinator
            && from_node.parent_id.as_deref() == Some(to.as_str());
        let organizer_to_foreman = super::rules::is_organizer_agent(&from_node.agent)
            && super::rules::is_foreman_agent(&to_node.agent);
        let should_wake = settings.siblings_wake
            || caller_owns_target
            || caller_coordinates_target
            || coordinator_reports_up
            || organizer_to_foreman;
        if should_wake {
            let _ = runtime.cancel_pending_retry(&to).await;
            runtime
                .notify(&to)
                .await
                .map_err(|error| runtime_error(&error))?;
        }
        // Watch the target turn so completion still wakes the caller if the
        // target finishes with final text instead of sending an explicit `talk`
        // answer: covers parent/coordinator->child AND sibling Q&A with
        // `request_reply: true` (keyed by `(caller, to)`, never clobbering
        // the parent's `(parent, to)` completion watcher or an active
        // `subagent(...)` watcher).
        let owns_child = caller_owns_target || caller_coordinates_target;
        let should_watch_parent = owns_child
            && (to_node.role == escape_subagents::Role::Coordinator
                || kind == "question"
                || request_reply);
        let should_watch_sibling =
            is_sibling && (request_reply || kind == "question") && kind != "answer";
        if should_wake && (should_watch_parent || should_watch_sibling) {
            let child_timeout =
                super::wait::effective_child_timeout(settings.timeout, to_node.role);
            let description = to_info.title.unwrap_or_else(|| to.clone());
            super::wait::spawn_talk_reply_watcher(
                runtime.clone(),
                caller,
                to.clone(),
                to_node.agent,
                description,
                message_id.clone(),
                enqueued_ms,
                child_timeout,
                owns_child,
            );
        }
        let mut res_meta = serde_json::Map::new();
        res_meta.insert("messageID".to_owned(), Value::String(message_id.clone()));
        res_meta.insert("deliveredTo".to_owned(), Value::String(to.clone()));
        res_meta.insert("kind".to_owned(), Value::String(kind.clone()));
        res_meta.insert("woke".to_owned(), Value::Bool(should_wake));
        if let Some(topic) = topic {
            res_meta.insert("topic".to_owned(), Value::String(topic));
        }
        if let Some(reply_to) = reply_to {
            res_meta.insert("replyTo".to_owned(), Value::String(reply_to));
        }
        let output = if request_reply || kind == "question" {
            format!("{kind} delivered to {to} (messageID: {message_id})")
        } else {
            format!("{kind} delivered to {to}")
        };
        Ok(ToolResult::text(output).with_metadata(Value::Object(res_meta)))
    }
}
