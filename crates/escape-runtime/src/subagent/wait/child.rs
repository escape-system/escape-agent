use std::time::Duration;

use escape_tools::ToolError;
use serde_json::Value;

use crate::runtime::{Runtime, WaitHandle};
use crate::subagent::protocol::{
    after_prompt, assistant_failure, child_state, final_assistant_text,
};
use crate::subagent::roster::{
    coordinator_min_progress_age, has_busy_coordinated_child, has_busy_harness_child,
};
use crate::subagent::tree::{runtime_error, store_error};

/// Safety wakeup interval while waiting for [`Runtime::roster_wake`] notifications.
/// Normal completion, inbox emission, background detach, and actor stop wake
/// immediately via `roster_wake`; this cap bounds detection of direct store
/// mutations such as session deletion.
const WAIT_SAFETY_WAKE: Duration = Duration::from_millis(400);

/// Grace allowed for an interrupted child to settle before a timeout report is
/// delivered to the parent.
pub(super) const TIMEOUT_SETTLE_GRACE: Duration = Duration::from_millis(2_500);

/// Duration a queued prompt may stay unpromoted before the child is considered dead.
const CHILD_START_GRACE: Duration = Duration::from_secs(5);

/// Minimum wall-clock ceiling applied when minute-scale inactivity timeouts are active.
const MIN_WALL_CAP: Duration = Duration::from_secs(4 * 3_600);
const WALL_CAP_MULTIPLIER: u32 = 6;
const MINUTE_SCALE_THRESHOLD: Duration = Duration::from_secs(60);

fn wall_cap_for(idle_timeout: Duration) -> Duration {
    if idle_timeout < MINUTE_SCALE_THRESHOLD {
        // Preserve exact strict deadlines for sub-minute deterministic tests.
        idle_timeout
    } else {
        idle_timeout
            .saturating_mul(WALL_CAP_MULTIPLIER)
            .max(MIN_WALL_CAP)
    }
}

pub(super) fn parse_timeout_detail(raw: &str) -> (&str, Option<u64>, Option<u64>) {
    let mut parts = raw.split(':');
    let kind = parts
        .next()
        .filter(|s| !s.is_empty())
        .unwrap_or("inactivity");
    let elapsed = parts.next().and_then(|s| s.parse::<u64>().ok());
    let idle = parts.next().and_then(|s| s.parse::<u64>().ok());
    (kind, elapsed, idle)
}

async fn send_pre_timeout_checkpoint(runtime: &Runtime, child: &str, idle_secs: u64) {
    let mins = idle_secs.div_ceil(60).max(1);
    let item = escape_store::NewInbox {
        id: escape_types::MessageId::new().into_inner(),
        session_id: child.to_owned(),
        kind: "synthetic".to_owned(),
        payload: serde_json::json!({
            "text": format!(
                "[Checkpoint Notice] No forward progress has been recorded for ~{mins}m. \
                 If you are finishing or blocked, write key findings and partial edits to a \
                 `scope=\"tree\"` context box (`box_write`) and return a concise checkpoint summary now."
            ),
            "metadata": { "source": "timeout_warning" }
        }),
        delivery: escape_store::Delivery::Steer,
    };
    if let Err(error) = runtime.enqueue_and_emit(item).await {
        tracing::warn!(child = %child, %error, "failed to enqueue pre-timeout checkpoint notice");
        return;
    }
    if let Err(error) = runtime.notify(child).await {
        tracing::warn!(child = %child, %error, "failed to wake child for pre-timeout checkpoint notice");
    }
}

/// Wait on the child until this prompt's turn has produced a final answer.
///
/// Completion requires the prompt marker to exist **and** either a non-empty
/// final assistant text while idle, or a durable failure/cancel outcome. An
/// idle session before the marker is delivered (or before any assistant
/// message exists) keeps waiting until the start grace expires: it is the
/// actor's pre-execution state, not a completed turn.
///
/// Error paths that bypass [`crate::turn`]'s settle step leave no idle row, so
/// the child session's existence, an errored assistant message and a prompt
/// that was never promoted are all treated as terminal failures.
///
/// `detach` is the foreground wait handle: when its Wait Manager wait is
/// detached, the wait returns `("detached", "")` **without** touching the child.
/// Watchers pass `None`, so a detach request can never shorten a background
/// delivery.
fn evaluate_idle_child(
    durable: Option<&str>,
    tail: &[Value],
    observed_activity: bool,
) -> Option<(String, String)> {
    let has_assistant = tail
        .iter()
        .any(|message| message.get("type").and_then(Value::as_str) == Some("assistant"));
    let state = child_state(tail, durable);
    if let Some(state @ ("failed" | "cancelled")) = state {
        let text = match final_assistant_text(tail).trim() {
            "" => format!("subagent {state}"),
            text => text.to_owned(),
        };
        return Some((state.to_owned(), text));
    }
    if let Some((state, text)) = assistant_failure(tail) {
        return Some((state, text));
    }
    if has_assistant {
        let text = final_assistant_text(tail);
        if text.trim().is_empty() {
            return Some((
                "failed".to_owned(),
                "subagent finished without final text".to_owned(),
            ));
        }
        // Assistant text alone is not a result: only a turn the child
        // settled as `succeeded` may be reported as completed. A child
        // that went idle without settling (the actor died, or an error
        // path bypassed `turn::settle`) did not deliver.
        if state == Some("completed") {
            return Some(("completed".to_owned(), text));
        }
        return Some((
            "failed".to_owned(),
            "subagent ended without a settled outcome".to_owned(),
        ));
    }
    observed_activity.then(|| {
        (
            "failed".to_owned(),
            "subagent ended without a final message".to_owned(),
        )
    })
}

async fn coordinator_holds_on_busy_children(
    runtime: &Runtime,
    store: &escape_store::Store,
    child: &str,
    tail: &[Value],
    outcome_state: &str,
    yielded_after_assistants: &mut Option<usize>,
    yield_drained_since: &mut Option<tokio::time::Instant>,
) -> bool {
    if outcome_state != "completed" {
        return false;
    }
    let child_node = store.session_node(child).await.ok().flatten();
    if child_node
        .as_ref()
        .is_none_or(|node| node.role != "coordinator")
    {
        return false;
    }
    let assistant_count = tail
        .iter()
        .filter(|m| m.get("type").and_then(Value::as_str) == Some("assistant"))
        .count();
    let busy_coordinator_work = has_busy_harness_child(runtime, child, None).await
        || has_busy_coordinated_child(runtime, child).await;
    if busy_coordinator_work {
        *yielded_after_assistants = Some(assistant_count);
        *yield_drained_since = None;
        true
    } else if let Some(prev_count) = *yielded_after_assistants
        && assistant_count <= prev_count
    {
        let drained_start = *yield_drained_since.get_or_insert_with(tokio::time::Instant::now);
        drained_start.elapsed() < CHILD_START_GRACE
    } else {
        false
    }
}

#[allow(clippy::too_many_arguments)]
async fn evaluate_child_step(
    runtime: &Runtime,
    store: &escape_store::Store,
    child: &str,
    prompt_id: &str,
    settled_idle: bool,
    durable: Option<&str>,
    started_observed: &mut bool,
    observed_activity: &mut bool,
    unstarted_since: &mut Option<tokio::time::Instant>,
    yield_state: &mut (Option<usize>, Option<tokio::time::Instant>),
) -> Result<Option<(String, String)>, ToolError> {
    let messages = runtime
        .list_all_messages(child)
        .await
        .map_err(|error| runtime_error(&error))?;
    let (started, tail) = after_prompt(&messages, prompt_id);
    if started {
        *started_observed = true;
        if !settled_idle {
            *observed_activity = true;
        }
        *unstarted_since = None;
    } else if messages.is_empty() && settled_idle {
        let start = *unstarted_since.get_or_insert_with(tokio::time::Instant::now);
        if start.elapsed() >= CHILD_START_GRACE {
            return Ok(Some((
                "failed".to_owned(),
                "child never started".to_owned(),
            )));
        }
    } else {
        *unstarted_since = None;
    }
    if settled_idle
        && started
        && let Some(outcome) = evaluate_idle_child(durable, tail, *observed_activity)
        && !coordinator_holds_on_busy_children(
            runtime,
            store,
            child,
            tail,
            &outcome.0,
            &mut yield_state.0,
            &mut yield_state.1,
        )
        .await
    {
        return Ok(Some(outcome));
    }
    Ok(None)
}

pub(super) async fn wait_child(
    runtime: &Runtime,
    child: &str,
    prompt_id: &str,
    timeout: Option<Duration>,
    detach: Option<&WaitHandle>,
) -> Result<(String, String), ToolError> {
    let started_at = tokio::time::Instant::now();
    let wall_cap = timeout.map(wall_cap_for);
    let store = &runtime.inner.config.store;
    let mut started_observed = false;
    let mut observed_activity = false;
    let mut unstarted_since: Option<tokio::time::Instant> = None;
    let mut yield_state = (None::<usize>, None::<tokio::time::Instant>);
    let mut checkpoint_warned = false;
    let detach_future = async {
        match detach {
            Some(handle) => handle.detached().await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(detach_future);
    loop {
        if runtime.inner.shutdown.is_cancelled() {
            return Err(runtime_error(&crate::RuntimeError::Shutdown));
        }
        // Register wake BEFORE inspecting store/actor state so no completion,
        // emit, or background detach occurring mid-check can be lost.
        let wake = runtime.inner.roster_wake.notified();
        tokio::pin!(wake);
        wake.as_mut().enable();

        if detach.is_some_and(WaitHandle::is_detached) {
            return Ok(("detached".to_owned(), String::new()));
        }
        let Some((durable, retrying, restarting, waiting_permission, settled_idle)) =
            poll_child_state(runtime, store, child).await?
        else {
            return Ok(("failed".to_owned(), "session deleted".to_owned()));
        };
        let idle_eval = if started_observed && !settled_idle {
            unstarted_since = None;
            None
        } else {
            evaluate_child_step(
                runtime,
                store,
                child,
                prompt_id,
                settled_idle,
                durable.as_deref(),
                &mut started_observed,
                &mut observed_activity,
                &mut unstarted_since,
                &mut yield_state,
            )
            .await?
        };
        if let Some(outcome) = idle_eval {
            return Ok(outcome);
        }
        let elapsed = started_at.elapsed();
        let mut raw_idle = runtime
            .last_progress_age(child)
            .map_or(elapsed, |age| age.min(elapsed));
        if let Some(worker_age) = coordinator_min_progress_age(runtime, child).await {
            raw_idle = raw_idle.min(worker_age.min(elapsed));
        }
        let effective_idle = if retrying || restarting || waiting_permission {
            Duration::ZERO
        } else {
            raw_idle
        };
        if let Some(outcome) = check_wait_timeout(
            runtime,
            child,
            timeout,
            wall_cap,
            elapsed,
            effective_idle,
            waiting_permission,
            detach,
            &mut checkpoint_warned,
        )
        .await
        {
            return Ok(outcome);
        }
        let next_wake =
            wait_timeout_step(timeout, wall_cap, elapsed, effective_idle, unstarted_since);
        tokio::select! {
            biased;
            () = runtime.inner.shutdown.cancelled() => {
                return Err(runtime_error(&crate::RuntimeError::Shutdown));
            }
            () = &mut detach_future => {
                return Ok(("detached".to_owned(), String::new()));
            }
            () = &mut wake => {}
            () = tokio::time::sleep(next_wake) => {}
        }
    }
}

async fn poll_child_state(
    runtime: &Runtime,
    store: &escape_store::Store,
    child: &str,
) -> Result<Option<(Option<String>, bool, bool, bool, bool)>, ToolError> {
    let Some(session) = store
        .get_session(child)
        .await
        .map_err(|error| store_error(&error))?
    else {
        return Ok(None);
    };
    let durable = session
        .get("outcome")
        .and_then(Value::as_str)
        .map(str::to_owned);
    let idle = if runtime.is_actor_running(child) {
        false
    } else {
        runtime
            .is_idle(child)
            .await
            .map_err(|error| runtime_error(&error))?
    };
    // A child waiting out a scheduled transient auto-retry timer, an atomic
    // observer restart handoff, or an unanswered human permission prompt has
    // not stalled or settled.
    let retrying = idle && runtime.has_pending_retry(child).await;
    let restarting = runtime
        .inner
        .subagents
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .restarting
        .contains(child);
    let waiting_permission = runtime.is_waiting_permission(child);
    let settled_idle = idle && !retrying && !restarting && !waiting_permission;
    Ok(Some((
        durable,
        retrying,
        restarting,
        waiting_permission,
        settled_idle,
    )))
}

#[allow(clippy::too_many_arguments)]
async fn check_wait_timeout(
    runtime: &Runtime,
    child: &str,
    timeout: Option<Duration>,
    wall_cap: Option<Duration>,
    elapsed: Duration,
    effective_idle: Duration,
    waiting_permission: bool,
    detach: Option<&WaitHandle>,
    checkpoint_warned: &mut bool,
) -> Option<(String, String)> {
    let (Some(idle_limit), Some(cap)) = (timeout, wall_cap) else {
        return None;
    };
    let minute_scale = idle_limit >= MINUTE_SCALE_THRESHOLD;
    if !*checkpoint_warned && minute_scale && effective_idle >= idle_limit.mul_f64(0.8) {
        *checkpoint_warned = true;
        send_pre_timeout_checkpoint(runtime, child, effective_idle.as_secs()).await;
    }
    let kind = if minute_scale {
        if !waiting_permission && elapsed >= cap {
            "wall_cap"
        } else if effective_idle >= idle_limit {
            "inactivity"
        } else {
            return None;
        }
    } else if elapsed >= cap || effective_idle >= idle_limit {
        "inactivity"
    } else {
        return None;
    };
    if detach.is_some_and(WaitHandle::is_detached) {
        return Some(("detached".to_owned(), String::new()));
    }
    Some((
        "running".to_owned(),
        format!("{kind}:{}:{}", elapsed.as_secs(), effective_idle.as_secs()),
    ))
}

fn wait_timeout_step(
    idle_limit: Option<Duration>,
    wall_cap: Option<Duration>,
    elapsed: Duration,
    effective_idle: Duration,
    unstarted_since: Option<tokio::time::Instant>,
) -> Duration {
    let mut next_wake = WAIT_SAFETY_WAKE;
    if let Some(limit) = idle_limit {
        let rem = limit.saturating_sub(effective_idle);
        next_wake = next_wake.min(rem.max(Duration::from_millis(10)));
    }
    if let Some(cap) = wall_cap {
        let rem = cap.saturating_sub(elapsed);
        next_wake = next_wake.min(rem.max(Duration::from_millis(10)));
    }
    if let Some(start) = unstarted_since {
        let remaining_grace = CHILD_START_GRACE.saturating_sub(start.elapsed());
        next_wake = next_wake.min(remaining_grace.max(Duration::from_millis(20)));
    }
    next_wake
}
