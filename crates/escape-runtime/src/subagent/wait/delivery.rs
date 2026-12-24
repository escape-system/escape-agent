use escape_store::{Delivery, NewInbox};
use escape_types::MessageId;
use escape_types::payload::parse_step_limit;
use serde_json::{Value, json};

use crate::runtime::Runtime;
use crate::subagent::protocol::{envelope, envelope_reason};
use crate::subagent::settings::settings_for_session;

/// Mirrors a terminal state decided by the parent-side wait onto the child's
/// durable session row.
///
/// [`wait_child`](super::child::wait_child) can conclude a child failed without
/// the child's own turn ever recording that: a prompt that never started, a
/// child that produced no final text, or a timeout. Without this write the
/// parent's tool result says `failed` while `session_v2.idle_outcome` still
/// says `succeeded`, so the durable record disagrees with the delivered
/// outcome.
///
/// Idempotent: when the child already recorded the same terminal outcome the
/// row is left untouched, so this never rewrites `time_idle` for a child that
/// settled itself.
pub(super) async fn persist_child_outcome(runtime: &Runtime, child: &str, state: &str) {
    let outcome = match state {
        "failed" => "failed",
        "cancelled" => "interrupted",
        _ => return,
    };
    let store = &runtime.inner.config.store;
    match store.get_session(child).await {
        Ok(Some(session)) => {
            // The child already recorded a failure-ish terminal state that
            // agrees with the parent-side view: do not rewrite it.
            if let Some("failed" | "interrupted") = session.get("outcome").and_then(Value::as_str) {
                return;
            }
            // `succeeded`, `step_limit` (a completed turn with a qualifier) or
            // no outcome at all contradicts the failure the parent is about to
            // deliver; that is the divergence to repair.
        }
        Ok(None) => return,
        Err(error) => {
            tracing::warn!(
                child = %child,
                error = %error,
                "subagent outcome could not be read back from the child session"
            );
            return;
        }
    }
    // Tolerance is deliberate and explicit: the store now reports `NotFound`
    // for a session that no longer exists, and a child deleted concurrently is
    // a legitimate outcome here. Nothing is faked — the parent-side report is
    // already `failed`; this durable mirror simply has no row to write.
    if let Err(error) = store
        .mark_session_idle(child, escape_types::now_millis(), outcome)
        .await
    {
        tracing::warn!(
            child = %child,
            error = %error,
            "subagent outcome was not persisted on the child session"
        );
    }
}

/// Appends the step-budget qualifier to a completed child's envelope and
/// records it in the parent-facing metadata.
///
/// `steps == None` leaves both untouched, so every other delivery path stays
/// byte-identical. The state stays `completed`: the child did answer, and the
/// qualifier is the honest caveat on that answer.
pub(crate) fn apply_step_limit(body: &str, metadata: &mut Value, steps: Option<u64>) -> String {
    let Some(steps) = steps else {
        return body.to_owned();
    };
    metadata["stepLimit"] = json!(true);
    metadata["steps"] = json!(steps);
    format!("{body}\n[step budget exhausted after {steps} steps; result may be incomplete]")
}

/// Steps consumed by the child's last settled turn when it stopped at its step
/// budget.
///
/// The marker is durable in two places: `session_v2.idle_reason` (the reason
/// [`super::protocol`](crate::subagent::protocol) parses) and the child's own
/// `session.execution.step_limit` event, which the runtime publishes after the
/// terminal execution event. The event is authoritative for a `succeeded`
/// turn, because `idle_reason` is internal and the store surfaces it only for
/// interrupted and step-limited rows.
async fn child_step_limit(runtime: &Runtime, child: &str) -> Option<u64> {
    let store = &runtime.inner.config.store;
    if let Ok(Some(node)) = store.session_node(child).await
        && let Some(steps) = node.idle_reason.as_deref().and_then(parse_step_limit)
    {
        return Some(steps);
    }
    let mut after = 0;
    let mut marker: Option<(i64, u64)> = None;
    let mut terminal = 0;
    loop {
        let events = store.events_after(child, after, 1_000).await.ok()?;
        let Some(last) = events.last() else {
            break;
        };
        after = last.seq;
        for event in &events {
            match event.kind.as_str() {
                "session.execution.succeeded"
                | "session.execution.failed"
                | "session.execution.interrupted" => terminal = event.seq,
                "session.execution.step_limit" => {
                    if let Some(steps) = event.data.get("steps").and_then(Value::as_u64) {
                        marker = Some((event.seq, steps));
                    }
                }
                _ => {}
            }
        }
        if events.len() < 1_000 {
            break;
        }
    }
    // A marker from an older turn is stale: only one after the newest
    // terminal execution event describes the child's last settled turn.
    marker
        .filter(|(seq, _)| *seq > terminal)
        .map(|(_, steps)| steps)
}

pub(crate) async fn deliver_subagent_result(
    runtime: &Runtime,
    parent: &str,
    child: &str,
    agent: &str,
    description: &str,
    outcome: (String, String, Option<String>),
) {
    deliver_subagent_result_with_persist(runtime, parent, child, agent, description, outcome, true)
        .await;
}

pub(super) async fn deliver_subagent_result_with_persist(
    runtime: &Runtime,
    parent: &str,
    child: &str,
    agent: &str,
    description: &str,
    (state, text, reason): (String, String, Option<String>),
    persist_outcome: bool,
) {
    if persist_outcome {
        persist_child_outcome(runtime, child, &state).await;
    }
    if escape_types::is_automation_run_session(child) {
        return;
    }
    // Operator policy: `0` (the default) replays the full child report.
    let limit = settings_for_session(runtime, parent)
        .await
        .report_char_limit;
    let text = if text.trim().is_empty() {
        "subagent failed".to_owned()
    } else {
        text
    };
    let mut body = match &reason {
        Some(reason) => envelope_reason(&state, child, Some(description), reason, &text, limit),
        None => envelope(&state, child, Some(description), &text, limit),
    };
    let mut metadata = json!({
        "source": "subagent",
        "childID": child,
        "agent": agent,
        "state": state,
    });
    if matches!(state.as_str(), "failed" | "cancelled") {
        metadata["resumable"] = json!(true);
        if !body.contains("subagent(sessionID=") {
            use std::fmt::Write as _;
            let _ = write!(
                body,
                "\n[resumable: session {child} retains all prior context and file reads. Continue it with subagent(sessionID=\"{child}\", prompt=\"...\") or inspect via digest(session_id=\"{child}\") — do NOT spawn a fresh duplicate (retry) session.]"
            );
        }
    }
    if let Some(reason) = &reason {
        metadata["reason"] = json!(reason);
    }
    let steps = match &reason {
        Some(reason) => parse_step_limit(reason),
        None => None,
    }
    .or(match state.as_str() {
        "completed" => child_step_limit(runtime, child).await,
        _ => None,
    });
    body = super::apply_step_limit(&body, &mut metadata, steps);
    let payload = json!({ "text": body, "metadata": metadata });
    let item = NewInbox {
        id: MessageId::new().into_inner(),
        session_id: parent.to_owned(),
        kind: "synthetic".to_owned(),
        payload,
        delivery: Delivery::Steer,
    };
    if let Err(error) = runtime.enqueue_and_emit(item).await {
        tracing::warn!(parent = %parent, error = %error, "subagent completion was not delivered");
        return;
    }
    if let Err(error) = runtime.notify(parent).await {
        tracing::warn!(parent = %parent, error = %error, "subagent completion did not wake the parent");
    }
}
