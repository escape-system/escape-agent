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
    runtime_error, write_error,
};

#[derive(Debug, Clone)]
pub(super) struct WriteSessionTool {
    pub(super) runtime: Runtime,
}

#[async_trait::async_trait]
impl Tool for WriteSessionTool {
    fn name(&self) -> &'static str {
        "session_write"
    }

    fn description(&self) -> &'static str {
        "Write text into a descendant session (or self), or cleanly stop a running descendant with `interrupt: true` (omitting `text`). Siblings and parents are rejected by policy: use `talk` for them. `delivery:\"steer\"` (default) wakes an idle target or joins an active turn at its next step boundary; `delivery:\"queue\"` wakes an idle target or queues for the next turn after an active turn completes (never injects mid-turn). Returns a confirmation naming the target and delivery mode."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "session_id": { "type": "string", "description": "Target session id." },
                "text": { "type": "string", "description": "Message text to deliver. Optional when `interrupt: true` (omitting `text` cleanly stops the target without starting a new turn)." },
                "delivery": { "type": "string", "enum": ["steer", "queue"], "description": "steer (default) wakes the target or joins its active turn at the next step boundary; queue wakes an idle target or runs as the next turn after a busy turn finishes." },
                "interrupt": { "type": "boolean", "description": "Interrupt the target's current execution first. When true with no `text`, stops the target without waking it." },
                "kind": { "type": "string", "enum": ["note", "question", "answer"], "description": "Peer message kind (default `note`), matching `talk`'s vocabulary." },
                "topic": { "type": "string", "enum": ["build", "test", "conveyor", "deploy", "verification", "job"], "description": "Required structured topic for organizer<->foreman conveyor work; ignored for other targets." },
                "reply_to": { "type": "string", "description": "Message id of the peer message this one answers. Echoed into the row's metadata as `metadata.replyTo`, which the timeline uses to pair an answer with its question." }
            },
            "required": ["session_id"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let runtime = &self.runtime;
        let caller = ctx.session_id.clone();
        let to = match optional_str(&input, "session_id")
            .or_else(|| optional_str(&input, "sessionID"))
            .or_else(|| optional_str(&input, "to"))
        {
            Some(target) => target,
            None => required_str(&input, "session_id")?,
        };
        let interrupt = optional_bool(&input, "interrupt").unwrap_or(false);
        let text = optional_str(&input, "text");
        if !interrupt && text.is_none() {
            return Err(ToolError::new(
                "InvalidToolInput: text is required unless interrupt=true",
            ));
        }
        let kind = match optional_str(&input, "kind").as_deref() {
            None | Some("note") => "note".to_owned(),
            Some("question") => "question".to_owned(),
            Some("answer") => "answer".to_owned(),
            Some(other) => {
                return Err(ToolError::new(format!(
                    "InvalidToolInput: kind must be note, question or answer, got {other:?}"
                )));
            }
        };
        let reply_to = optional_str(&input, "reply_to");
        let settings = settings_for_session(runtime, &caller).await;
        let delivery = match optional_str(&input, "delivery").as_deref() {
            None | Some("steer") => Delivery::Steer,
            Some("queue") => Delivery::Queue,
            Some(other) => {
                return Err(ToolError::new(format!(
                    "InvalidToolInput: unknown delivery {other:?}"
                )));
            }
        };
        let from_node = load_node(runtime, &caller).await?;
        let to_node = load_node(runtime, &to).await?;
        let tree = load_tree(runtime, &[caller.clone(), to.clone()]).await?;
        let directory = ctx.directory.to_string_lossy().into_owned();
        super::rules::check_foreman_direct_for_kind(
            runtime,
            &caller,
            &directory,
            "session_write",
            "WriteScopeError",
            &from_node,
            &to_node,
            Some(&kind),
            reply_to.as_deref(),
        )
        .await?;
        let topic = optional_str(&input, "topic");
        if text.is_some() {
            super::rules::check_conveyor_topic_for_kind(
                runtime,
                &caller,
                &directory,
                "session_write",
                "WriteScopeError",
                topic.as_deref(),
                &from_node,
                &to_node,
                Some(&kind),
                reply_to.as_deref(),
            )
            .await?;
        }
        Policy::new(settings.limits.clone())
            .can_write(&from_node, &to_node, &tree)
            .map_err(|error| write_error(&error))?;

        loop {
            let result = {
                let mut state = runtime.inner.subagents.lock().expect("subagent state");
                state
                    .write_budget(&caller, &settings.limits)
                    .try_write(escape_types::now_millis())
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

        if interrupt {
            let stopped = runtime
                .interrupt_with_reason(&to, escape_types::InterruptReason::Superseded)
                .await
                .map_err(|error| runtime_error(&error))?;
            if text.is_none() {
                let meta = json!({
                    "sessionID": to,
                    "interrupted": stopped,
                });
                let notice = if stopped {
                    format!("interrupted {to} without re-prompting")
                } else {
                    format!("{to} had no running turn to interrupt")
                };
                return Ok(ToolResult::text(notice).with_metadata(meta));
            }
        }
        let text = text.expect("checked non-empty above");
        let item_id = MessageId::new().into_inner();
        let mut metadata = json!({
            "source": "peer",
            "from": caller,
            "agent": from_node.agent,
            "kind": kind,
            "messageID": item_id,
        });
        if let Some(reply_to) = &reply_to {
            // Same caller-supplied correlation `talk` records; omitted, never
            // `null`, when the caller names no reply target.
            metadata["replyTo"] = json!(reply_to);
        }
        if let Some(topic) = &topic {
            metadata["topic"] = json!(topic);
        }
        // Materialised at admission (same as `talk`), so a queued write is
        // readable in the target's history before it is delivered.
        runtime
            .enqueue_materialized(NewInbox {
                id: item_id.clone(),
                session_id: to.clone(),
                kind: "synthetic".to_owned(),
                payload: json!({
                    "text": text,
                    "kind": kind,
                    "from": caller,
                    "agent": from_node.agent,
                    "sender_session_id": caller,
                    "sender_agent": from_node.agent,
                    "request_reply": false,
                    "metadata": metadata,
                }),
                delivery,
            })
            .await
            .map_err(|error| runtime_error(&error))?;
        // Same ephemeral notification `talk` publishes, so a write is not
        // second-class in the drawer.
        let peer_info = load_info(runtime, &to).await?;
        runtime
            .emit(
                &to,
                &peer_info.location.directory,
                SubagentPeerMessage {
                    session_id: to.clone(),
                    from: caller.clone(),
                    agent: from_node.agent.clone(),
                    kind: kind.clone(),
                    text: text.clone(),
                    request_reply: false,
                    message_id: item_id.clone(),
                },
            )
            .await
            .map_err(|error| runtime_error(&error))?;
        // Always wake the target actor after enqueueing so `queue` deliveries reach
        // idle subagents instead of sitting inert in SQLite; `promote_steers`
        // keeps `queue` rows out of an in-flight turn until the next turn.
        let _ = runtime.cancel_pending_retry(&to).await;
        runtime
            .notify(&to)
            .await
            .map_err(|error| runtime_error(&error))?;
        if caller != to {
            let to_info = load_info(runtime, &to).await.ok();
            let caller_is_root =
                from_node.depth == 0 && from_node.role == escape_subagents::Role::Primary;
            let report_target = if caller_is_root {
                caller.clone()
            } else {
                to_info
                    .as_ref()
                    .and_then(|info| info.metadata.as_ref())
                    .and_then(|meta| meta.get("coordinatorID"))
                    .and_then(Value::as_str)
                    .map_or_else(|| caller.clone(), str::to_owned)
            };
            // Do not clobber an active `subagent(...)` watcher on a non-interrupting
            // mid-turn steer/queue note; only attach a watcher when superseding via
            // `interrupt: true` or when no watcher is already active for this child.
            let has_active_watcher = runtime
                .inner
                .subagents
                .lock()
                .expect("subagent state")
                .active_watchers
                .contains_key(&(report_target.clone(), to.clone()));
            if interrupt || !has_active_watcher {
                let description = to_info
                    .and_then(|info| info.title)
                    .unwrap_or_else(|| to.clone());
                let child_timeout =
                    super::wait::effective_child_timeout(settings.timeout, to_node.role);
                if to_node.role == escape_subagents::Role::Coordinator {
                    super::wait::spawn_talk_reply_watcher(
                        runtime.clone(),
                        report_target,
                        to.clone(),
                        to_node.agent,
                        description,
                        item_id.clone(),
                        escape_types::now_millis(),
                        child_timeout,
                        true,
                    );
                } else {
                    super::wait::spawn_watcher(
                        runtime.clone(),
                        report_target,
                        to.clone(),
                        to_node.agent,
                        description,
                        item_id.clone(),
                        child_timeout,
                    );
                }
            }
        }
        let notice = match delivery {
            Delivery::Steer => format!("wrote to {to} (delivery: steer)"),
            Delivery::Queue => format!(
                "queued for {to} (delivery: queue); runs immediately if idle or after the current turn finishes"
            ),
        };
        Ok(ToolResult::text(notice).with_metadata(json!({
            "sessionID": to,
            "messageID": item_id,
            "delivery": match delivery {
                Delivery::Steer => "steer",
                Delivery::Queue => "queue",
            },
            "interrupted": interrupt,
        })))
    }
}
