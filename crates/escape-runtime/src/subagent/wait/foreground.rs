use escape_store::{Delivery, NewInbox};
use escape_tools::{ToolError, ToolResult};
use escape_types::{MessageId, WaitStatus};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::runtime::{Runtime, WaitHandle};
use crate::subagent::protocol::envelope;
use crate::subagent::settings::SubagentSettings;
use crate::subagent::tree::runtime_error;

use super::child::wait_child;
use super::delivery::persist_child_outcome;
use super::watcher::{
    spawn_cancel_guard, spawn_timeout_watcher, spawn_watcher_tracked, timeout_failure,
};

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

#[allow(clippy::too_many_arguments, clippy::too_many_lines)]
pub(in crate::subagent) async fn finish_foreground(
    runtime: &Runtime,
    parent: &str,
    child: &str,
    agent: &str,
    description: &str,
    prompt_id: &str,
    settings: &SubagentSettings,
    cancel: Option<&CancellationToken>,
    wait: WaitHandle,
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
        Some(&wait),
    )
    .await;
    if let Some(guard) = guard {
        guard.abort();
    }
    let (state, text) = outcome?;
    let wait_id = wait.id().as_str().to_owned();
    let running = json!({
        "waitID": wait_id,
        "sessionID": child,
        "status": "running",
        "background": true,
    });
    if state == "detached" {
        // `POST /background` arrived while this turn waited on the child: hand
        // the wait to a watcher so the turn can continue. The child is not
        // interrupted; its final text is delivered as a synthetic message and
        // the watcher settles the wait terminal.
        spawn_watcher_tracked(
            runtime.clone(),
            parent.to_owned(),
            child.to_owned(),
            agent.to_owned(),
            description.to_owned(),
            prompt_id.to_owned(),
            settings.timeout,
            wait,
        );
        return Ok(ToolResult::text(running.to_string()).with_metadata(running));
    }
    if state == "running" {
        let (_, message, reason) = timeout_failure(child, settings.timeout, &text);
        let timeout_reason =
            reason.unwrap_or_else(|| format!("timeout after {}s", settings.timeout.as_secs()));
        if wait
            .settle_if_foreground(WaitStatus::Timeout, Some(&timeout_reason))
            .is_none()
        {
            // A detach won the race just before the timeout settle: the timeout
            // is inert, the child keeps running, and the watcher settles the
            // detached wait on its real terminal outcome.
            spawn_watcher_tracked(
                runtime.clone(),
                parent.to_owned(),
                child.to_owned(),
                agent.to_owned(),
                description.to_owned(),
                prompt_id.to_owned(),
                settings.timeout,
                wait,
            );
            return Ok(ToolResult::text(running.to_string()).with_metadata(running));
        }
        // The child consumed its full budget: cancel it now so it settles and
        // any pending permission ask is dropped, then report the timeout with
        // a short settle window instead of waiting another full timeout.
        match runtime
            .interrupt_with_reason(child, escape_types::InterruptReason::Inactivity)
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
            text,
        );
        // The timeout is a FAILURE for the caller: returning `Ok` here would be
        // reported as `session.tool.success`, and the parent model would plan on
        // a child that was just cancelled. The child id is in both the message
        // and the metadata so the model can resume it directly.
        let error = ToolError::new(message).with_metadata(json!({
            "sessionID": child,
            "status": "failed",
            "reason": timeout_reason,
            "resumable": true,
        }));
        return Err(error);
    }
    let status = match state.as_str() {
        "completed" => WaitStatus::Completed,
        "cancelled" => WaitStatus::Cancelled,
        _ => WaitStatus::Failed,
    };
    if matches!(wait.settle(status, None), Some(WaitStatus::Detached)) {
        // Detach won the race before this terminal settle was committed: the
        // wait is now terminal, but the result must go through the watcher so
        // the foreground tool returns the background handoff metadata.
        spawn_watcher_tracked(
            runtime.clone(),
            parent.to_owned(),
            child.to_owned(),
            agent.to_owned(),
            description.to_owned(),
            prompt_id.to_owned(),
            settings.timeout,
            wait,
        );
        return Ok(ToolResult::text(running.to_string()).with_metadata(running));
    }
    persist_child_outcome(runtime, child, &state).await;
    let body = envelope(&state, child, None, &text, settings.report_char_limit);
    if matches!(state.as_str(), "failed" | "cancelled") {
        // A child that failed or was interrupted is not a result the parent may
        // plan on: returning `Ok` here would be reported as
        // `session.tool.success` even though the child never produced one. The
        // envelope (with the child id and its final text) is the message, so the
        // model still sees what the child said before it failed.
        let resumable_body = append_resume_hint(&body, child);
        let error = ToolError::new(resumable_body).with_metadata(json!({
            "sessionID": child,
            "status": state,
            "resumable": true,
        }));
        return Err(error);
    }
    Ok(ToolResult::text(body).with_metadata(json!({ "sessionID": child, "status": state })))
}

fn append_resume_hint(body: &str, child: &str) -> String {
    if body.contains("subagent(sessionID=") {
        return body.to_owned();
    }
    format!(
        "{body}\n[resumable: session {child} retains all prior context and file reads. Continue it with subagent(sessionID=\"{child}\", prompt=\"...\") or inspect via digest(session_id=\"{child}\") — do NOT spawn a fresh duplicate (retry) session.]"
    )
}
