use std::time::Duration;

use oc_store::{Delivery, NewInbox};
use oc_tools::{ToolError, ToolResult};
use oc_types::MessageId;
use oc_types::payload::parse_step_limit;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;

use super::protocol::{
    after_prompt, assistant_failure, child_state, envelope, envelope_reason, final_assistant_text,
};
use super::settings::{SubagentSettings, settings_for_session};
use super::tree::{runtime_error, store_error};

/// Safety wakeup interval while waiting for [`Runtime::roster_wake`] notifications.
/// Normal completion, inbox emission, background detach, and actor stop wake
/// immediately via `roster_wake`; this cap bounds detection of direct store
/// mutations such as session deletion.
const WAIT_SAFETY_WAKE: Duration = Duration::from_millis(400);

/// Grace allowed for an interrupted child to settle before a timeout report is
/// delivered to the parent.
const TIMEOUT_SETTLE_GRACE: Duration = Duration::from_millis(500);

/// Duration a queued prompt may stay unpromoted before the child is considered dead.
const CHILD_START_GRACE: Duration = Duration::from_secs(2);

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
/// `detach_on` is the session whose `POST /background` request ends the wait:
/// when it is set, one pending request is consumed and the wait returns
/// `("detached", "")` **without** touching the child. Watchers pass `None`, so
/// a detach request can never shorten a background delivery.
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
    store: &oc_store::Store,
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
    let session_uses_harness = child_node
        .as_ref()
        .and_then(|node| node.model.as_deref())
        .and_then(|raw| raw.split_once('/'))
        .filter(|(p, id)| !p.is_empty() && !id.is_empty())
        .is_some_and(|(p, id)| {
            let clean_id = id.split('#').next().unwrap_or(id);
            runtime.model_uses_harness(&oc_types::ModelRef::new(p, clean_id))
        });
    let busy_coordinator_work = super::roster::has_busy_harness_child(runtime, child, None).await
        || (session_uses_harness
            && super::roster::has_busy_coordinated_child(runtime, child).await);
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
    store: &oc_store::Store,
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

async fn wait_child(
    runtime: &Runtime,
    child: &str,
    prompt_id: &str,
    timeout: Option<Duration>,
    detach_on: Option<&str>,
) -> Result<(String, String), ToolError> {
    let deadline = timeout.map(|timeout| tokio::time::Instant::now() + timeout);
    let store = &runtime.inner.config.store;
    let mut started_observed = false;
    let mut observed_activity = false;
    let mut unstarted_since: Option<tokio::time::Instant> = None;
    let mut yield_state = (None::<usize>, None::<tokio::time::Instant>);
    loop {
        if runtime.inner.shutdown.is_cancelled() {
            return Err(runtime_error(&crate::RuntimeError::Shutdown));
        }
        // Register wake BEFORE inspecting store/actor state so no completion,
        // emit, or background detach occurring mid-check can be lost.
        let wake = runtime.inner.roster_wake.notified();
        tokio::pin!(wake);
        wake.as_mut().enable();

        if let Some(session) = detach_on
            && runtime.has_background_request(session)
        {
            return Ok(("detached".to_owned(), String::new()));
        }
        let Some(session) = store
            .get_session(child)
            .await
            .map_err(|error| store_error(&error))?
        else {
            return Ok(("failed".to_owned(), "session deleted".to_owned()));
        };
        // The durable terminal outcome of the child's last settled turn. It is
        // written before the idle message, so it is the first source to trust.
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
        // A child waiting out a scheduled transient auto-retry timer or an atomic
        // observer restart handoff has not settled: keep watching until it finishes.
        let retrying = idle && runtime.has_pending_retry(child).await;
        let restarting = runtime
            .inner
            .subagents
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .restarting
            .contains(child);
        let settled_idle = idle && !retrying && !restarting;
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
        if let Some(next_wake) = wait_timeout_step(deadline, unstarted_since) {
            tokio::select! {
                biased;
                () = runtime.inner.shutdown.cancelled() => {
                    return Err(runtime_error(&crate::RuntimeError::Shutdown));
                }
                () = &mut wake => {}
                () = tokio::time::sleep(next_wake) => {}
            }
        } else {
            return Ok(("running".to_owned(), String::new()));
        }
    }
}

fn wait_timeout_step(
    deadline: Option<tokio::time::Instant>,
    unstarted_since: Option<tokio::time::Instant>,
) -> Option<Duration> {
    let now = tokio::time::Instant::now();
    if let Some(deadline) = deadline
        && now >= deadline
    {
        return None;
    }
    let mut next_wake = WAIT_SAFETY_WAKE;
    if let Some(deadline) = deadline {
        next_wake = next_wake.min(deadline.saturating_duration_since(now));
    }
    if let Some(start) = unstarted_since {
        let remaining_grace = CHILD_START_GRACE.saturating_sub(start.elapsed());
        next_wake = next_wake.min(remaining_grace.max(Duration::from_millis(20)));
    }
    Some(next_wake)
}

const COORDINATOR_TIMEOUT_FLOOR: Duration = Duration::from_secs(7200);
const COORDINATOR_TIMEOUT_THRESHOLD: Duration = Duration::from_secs(60);

/// Coordinators manage multiple worker waves in one run, so when normal
/// minute-scale subagent timeouts are active (`>= 60s`), keep at least 2 hours
/// before killing a coordinator session. Sub-minute test timeouts stay unchanged.
pub(super) fn effective_child_timeout(base: Duration, role: oc_subagents::Role) -> Duration {
    if role == oc_subagents::Role::Coordinator && base >= COORDINATOR_TIMEOUT_THRESHOLD {
        base.max(COORDINATOR_TIMEOUT_FLOOR)
    } else {
        base
    }
}

pub(super) fn spawn_watcher(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
) {
    spawn_watcher_inner(
        runtime,
        parent,
        child,
        agent,
        description,
        prompt_id,
        timeout,
        None,
    );
}

/// Like [`spawn_watcher`], for `Role::Coordinator` spawns/resumes: skips the
/// fallback `<subagent state="completed">` wake if the coordinator already
/// delivered a `talk(kind="answer"|"note")` reply to `parent` since launch.
pub(super) fn spawn_coordinator_watcher(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
) {
    spawn_watcher_inner(
        runtime,
        parent,
        child,
        agent,
        description,
        prompt_id,
        timeout,
        Some(oc_types::now_millis()),
    );
}

/// Watch a child/coordinator turn woken via `talk`, delivering its final output
/// if it finishes without sending an explicit `talk` reply back to `parent`.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_talk_reply_watcher(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    enqueued_ms: i64,
    timeout: Duration,
) {
    spawn_watcher_inner(
        runtime,
        parent,
        child,
        agent,
        description,
        prompt_id,
        timeout,
        Some(enqueued_ms),
    );
}

async fn has_peer_reply_since(
    runtime: &Runtime,
    parent: &str,
    child: &str,
    since_ms: i64,
    prompt_id: &str,
) -> bool {
    let matches_reply = |source: Option<&str>, from: Option<&str>, kind: Option<&str>| {
        source == Some("peer") && from == Some(child) && kind != Some("question")
    };
    if let Ok(messages) = runtime.list_all_messages(parent).await
        && messages.iter().rev().any(|msg| {
            let created = msg
                .pointer("/time/created")
                .and_then(Value::as_i64)
                .unwrap_or(0);
            created >= since_ms
                && msg.get("id").and_then(Value::as_str) != Some(prompt_id)
                && matches_reply(
                    msg.pointer("/metadata/source").and_then(Value::as_str),
                    msg.pointer("/metadata/from").and_then(Value::as_str),
                    msg.pointer("/metadata/kind").and_then(Value::as_str),
                )
        })
    {
        return true;
    }
    runtime
        .inner
        .config
        .store
        .list_inbox(parent)
        .await
        .is_ok_and(|rows| {
            rows.iter().any(|row| {
                row.get("type").and_then(Value::as_str) == Some("peer")
                    && row
                        .pointer("/payload/metadata/from")
                        .and_then(Value::as_str)
                        == Some(child)
                    && row
                        .pointer("/payload/metadata/kind")
                        .and_then(Value::as_str)
                        != Some("question")
            })
        })
}

#[allow(clippy::too_many_arguments)]
fn spawn_watcher_inner(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
    skip_if_peer_replied_since: Option<i64>,
) {
    let Some(watcher_id) = ({
        let mut state = runtime.inner.subagents.lock().expect("subagent state");
        let key = (parent.clone(), child.clone());
        let same_prompt = state
            .active_watchers
            .get(&key)
            .is_some_and(|(_, existing_prompt)| existing_prompt == &prompt_id);
        if same_prompt {
            None
        } else {
            let watcher_id = state.alloc_watcher_id();
            state
                .active_watchers
                .insert(key, (watcher_id, prompt_id.clone()));
            Some(watcher_id)
        }
    }) else {
        tracing::debug!(
            parent = %parent,
            child = %child,
            "watcher already active for child; skipping duplicate watcher"
        );
        return;
    };

    tokio::spawn(async move {
        let outcome = match wait_child(&runtime, &child, &prompt_id, Some(timeout), None).await {
            Ok((state, _)) if state == "running" => {
                interrupt_timed_out(&runtime, &child, &prompt_id).await;
                timeout_failure(timeout)
            }
            Ok((state, text)) => (state, text, None),
            Err(error) => {
                let reason = error.message.clone();
                ("failed".to_owned(), reason.clone(), Some(reason))
            }
        };
        let is_current = {
            let state = runtime.inner.subagents.lock().expect("subagent state");
            state
                .active_watchers
                .get(&(parent.clone(), child.clone()))
                .is_some_and(|(id, _)| *id == watcher_id)
        };
        if is_current {
            let already_replied = match skip_if_peer_replied_since {
                Some(since_ms) if outcome.0 == "completed" => {
                    has_peer_reply_since(&runtime, &parent, &child, since_ms, &prompt_id).await
                }
                _ => false,
            };
            if already_replied {
                persist_child_outcome(&runtime, &child, &outcome.0).await;
            } else {
                deliver_subagent_result(&runtime, &parent, &child, &agent, &description, outcome)
                    .await;
            }
        }
        {
            let mut state = runtime.inner.subagents.lock().expect("subagent state");
            let key = (parent.clone(), child.clone());
            if state
                .active_watchers
                .get(&key)
                .is_some_and(|(id, _)| *id == watcher_id)
            {
                state.active_watchers.remove(&key);
            }
        }
        runtime.inner.roster_wake.notify_waiters();
    });
}

/// Reports a timeout whose budget was already consumed by the caller.
///
/// The foreground path interrupts the child itself, so the watcher only gives
/// the actor a bounded settle window and then delivers the single timeout
/// failure. It never waits another full timeout.
fn spawn_timeout_watcher(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
) {
    let Some(watcher_id) = ({
        let mut state = runtime.inner.subagents.lock().expect("subagent state");
        let key = (parent.clone(), child.clone());
        let same_prompt = state
            .active_watchers
            .get(&key)
            .is_some_and(|(_, existing_prompt)| existing_prompt == &prompt_id);
        if same_prompt {
            None
        } else {
            let watcher_id = state.alloc_watcher_id();
            state
                .active_watchers
                .insert(key, (watcher_id, prompt_id.clone()));
            Some(watcher_id)
        }
    }) else {
        return;
    };
    tokio::spawn(async move {
        let _ = wait_child(
            &runtime,
            &child,
            &prompt_id,
            Some(TIMEOUT_SETTLE_GRACE),
            None,
        )
        .await;
        deliver_subagent_result(
            &runtime,
            &parent,
            &child,
            &agent,
            &description,
            timeout_failure(timeout),
        )
        .await;
        {
            let mut state = runtime.inner.subagents.lock().expect("subagent state");
            let key = (parent.clone(), child.clone());
            if state
                .active_watchers
                .get(&key)
                .is_some_and(|(id, _)| *id == watcher_id)
            {
                state.active_watchers.remove(&key);
            }
        }
        runtime.inner.roster_wake.notify_waiters();
    });
}

/// Interrupts `child` when the parent's execution token is cancelled. It runs
/// detached from the tool future, which the turn loop drops on cancellation.
fn spawn_cancel_guard(
    runtime: &Runtime,
    child: &str,
    prompt_id: &str,
    token: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    let runtime = runtime.clone();
    let child = child.to_owned();
    let prompt_id = prompt_id.to_owned();
    tokio::spawn(async move {
        token.cancelled().await;
        interrupt_timed_out(&runtime, &child, &prompt_id).await;
    })
}

/// Cancels a child that exhausted its timeout so its actor settles and any
/// pending permission ask is dropped, then waits a bounded settle grace.
async fn interrupt_timed_out(runtime: &Runtime, child: &str, prompt_id: &str) {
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
    let _ = wait_child(runtime, child, prompt_id, Some(TIMEOUT_SETTLE_GRACE), None).await;
}

fn timeout_failure(timeout: Duration) -> (String, String, Option<String>) {
    let reason = format!("timeout after {}s", timeout.as_secs());
    ("failed".to_owned(), reason.clone(), Some(reason))
}

/// Mirrors a terminal state decided by the parent-side wait onto the child's
/// durable session row.
///
/// [`wait_child`] can conclude a child failed without the child's own turn ever
/// recording that: a prompt that never started, a child that produced no final
/// text, or a timeout. Without this write the parent's tool result says
/// `failed` while `session_v2.idle_outcome` still says `succeeded`, so the
/// durable record disagrees with the delivered outcome.
///
/// Idempotent: when the child already recorded the same terminal outcome the
/// row is left untouched, so this never rewrites `time_idle` for a child that
/// settled itself.
async fn persist_child_outcome(runtime: &Runtime, child: &str, state: &str) {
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
        .mark_session_idle(child, oc_types::now_millis(), outcome)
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
/// [`super::protocol`] parses) and the child's own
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
    (state, text, reason): (String, String, Option<String>),
) {
    persist_child_outcome(runtime, child, &state).await;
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
    body = apply_step_limit(&body, &mut metadata, steps);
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

pub(super) async fn enqueue_prompt(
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
pub(super) async fn finish_foreground(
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

#[cfg(test)]
mod tests {
    use super::apply_step_limit;
    use serde_json::json;

    #[test]
    fn step_limit_qualifies_a_completed_envelope() {
        let mut metadata = json!({"state": "completed"});
        let body = apply_step_limit(
            "<subagent state=\"completed\">x</subagent>",
            &mut metadata,
            Some(7),
        );
        assert_eq!(
            metadata,
            json!({"state": "completed", "stepLimit": true, "steps": 7})
        );
        assert!(
            body.ends_with("\n[step budget exhausted after 7 steps; result may be incomplete]")
        );
    }

    #[test]
    fn no_step_limit_leaves_the_envelope_untouched() {
        let mut metadata = json!({"state": "completed"});
        assert_eq!(apply_step_limit("x", &mut metadata, None), "x");
        assert_eq!(metadata, json!({"state": "completed"}));
    }

    #[test]
    fn coordinator_timeout_floor_preserves_short_test_budgets() {
        use super::effective_child_timeout;
        use oc_subagents::Role;
        use std::time::Duration;

        assert_eq!(
            effective_child_timeout(Duration::from_secs(3600), Role::Coordinator),
            Duration::from_secs(7200)
        );
        assert_eq!(
            effective_child_timeout(Duration::from_secs(10800), Role::Coordinator),
            Duration::from_secs(10800)
        );
        assert_eq!(
            effective_child_timeout(Duration::from_secs(1), Role::Coordinator),
            Duration::from_secs(1)
        );
        assert_eq!(
            effective_child_timeout(Duration::from_secs(3600), Role::Subagent),
            Duration::from_secs(3600)
        );
    }
}
