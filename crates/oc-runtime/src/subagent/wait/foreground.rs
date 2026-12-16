use oc_store::{Delivery, NewInbox};
use oc_tools::{ToolError, ToolResult};
use oc_types::MessageId;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;
use crate::subagent::protocol::envelope;
use crate::subagent::settings::SubagentSettings;
use crate::subagent::tree::runtime_error;

use super::child::wait_child;
use super::delivery::persist_child_outcome;
use super::watcher::{spawn_cancel_guard, spawn_timeout_watcher, spawn_watcher};

pub(in crate::subagent) async fn enqueue_prompt(
    runtime: &Runtime,
    session: &str,
    prompt: &str,
    parent: &str,
    coordinator: Option<&str>,
) -> Result<String, ToolError> {
    let id = MessageId::new().into_inner();
    let mut metadata = json!({ "source": "subagent", "parentID": parent });
    if let Some(coord) = coordinator.map(str::trim).filter(|s| !s.is_empty()) {
        metadata["coordinatorID"] = json!(coord);
    }
    runtime
        .enqueue_and_emit(NewInbox {
            id: id.clone(),
            session_id: session.to_owned(),
            kind: "user".to_owned(),
            payload: json!({
                "text": prompt,
                "metadata": metadata,
            }),
            delivery: Delivery::Steer,
        })
        .await
        .map_err(|error| runtime_error(&error))?;
    Ok(id)
}

#[allow(clippy::too_many_arguments)]
pub(in crate::subagent) async fn finish_foreground(
    runtime: &Runtime,
    parent: &str,
    child: &str,
    agent: &str,
    description: &str,
    prompt_id: &str,
    settings: &SubagentSettings,
    cancel: Option<&CancellationToken>,
) -> Result<ToolResult, ToolError> {
    // The turn loop drops the tool future as soon as the execution is
    // cancelled; this detached guard is what stops the child in that case, so
    // an interrupted parent cannot leave an orphan burning tokens.
    let guard = cancel.map(|token| spawn_cancel_guard(runtime, child, prompt_id, token.clone()));
    let outcome = wait_child(
        runtime,
        child,
        prompt_id,
        Some(settings.timeout),
        Some(parent),
    )
    .await;
    if let Some(guard) = guard {
        guard.abort();
    }
    let (state, text) = outcome?;
    let running = json!({ "sessionID": child, "status": "running" });
    if state == "detached" {
        // `POST /background` arrived while this turn waited on the child: hand
        // the wait to a watcher so the turn can continue. The child is not
        // interrupted; its final text is delivered as a synthetic message.
        spawn_watcher(
            runtime.clone(),
            parent.to_owned(),
            child.to_owned(),
            agent.to_owned(),
            description.to_owned(),
            prompt_id.to_owned(),
            settings.timeout,
        );
        return Ok(ToolResult::text(running.to_string()).with_metadata(running));
    }
    if state == "running" {
        // The child consumed its full budget: cancel it now so it settles and
        // any pending permission ask is dropped, then report the timeout with
        // a short settle window instead of waiting another full timeout.
        match runtime
            .interrupt_with_reason(child, oc_types::InterruptReason::Inactivity)
            .await
        {
            Ok(true) => {}
            Ok(false) => {
                tracing::warn!(child = %child, "timed-out subagent had no running execution to interrupt");
            }
            Err(error) => {
                tracing::warn!(child = %child, error = %error, "timed-out subagent could not be interrupted");
            }
        }
        spawn_timeout_watcher(
            runtime.clone(),
            parent.to_owned(),
            child.to_owned(),
            agent.to_owned(),
            description.to_owned(),
            prompt_id.to_owned(),
            settings.timeout,
        );
        // The timeout is a FAILURE for the caller: returning `Ok` here would be
        // reported as `session.tool.success`, and the parent model would plan on
        // a child that was just cancelled. The child id is in both the message
        // and the metadata so the model can still tell which child timed out.
        let error = ToolError::new(format!(
            "subagent {child} timed out after {}s",
            settings.timeout.as_secs()
        ))
        .with_metadata(json!({
            "sessionID": child,
            "status": "failed",
            "reason": format!("timeout after {}s", settings.timeout.as_secs()),
        }));
        return Err(error);
    }
    persist_child_outcome(runtime, child, &state).await;
    let body = envelope(&state, child, None, &text, settings.report_char_limit);
    if matches!(state.as_str(), "failed" | "cancelled") {
        // A child that failed or was interrupted is not a result the parent may
        // plan on: returning `Ok` here would be reported as
        // `session.tool.success` even though the child never produced one. The
        // envelope (with the child id and its final text) is the message, so the
        // model still sees what the child said before it failed.
        let error = ToolError::new(body).with_metadata(json!({
            "sessionID": child,
            "status": state,
        }));
        return Err(error);
    }
    Ok(ToolResult::text(body).with_metadata(json!({ "sessionID": child, "status": state })))
}
