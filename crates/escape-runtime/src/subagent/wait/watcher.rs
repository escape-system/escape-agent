use std::time::Duration;

use escape_types::WaitStatus;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::runtime::{Runtime, WaitHandle};

use super::child::{TIMEOUT_SETTLE_GRACE, parse_timeout_detail, wait_child};
use super::delivery::{deliver_subagent_result_with_persist, persist_child_outcome};

const COORDINATOR_TIMEOUT_FLOOR: Duration = Duration::from_secs(7200);
const COORDINATOR_TIMEOUT_THRESHOLD: Duration = Duration::from_secs(60);

/// Coordinators manage multiple worker waves in one run, so when normal
/// minute-scale subagent timeouts are active (`>= 60s`), keep at least 2 hours
/// before killing a coordinator session. Sub-minute test timeouts stay unchanged.
pub(in crate::subagent) fn effective_child_timeout(
    base: Duration,
    role: escape_subagents::Role,
) -> Duration {
    if role == escape_subagents::Role::Coordinator && base >= COORDINATOR_TIMEOUT_THRESHOLD {
        base.max(COORDINATOR_TIMEOUT_FLOOR)
    } else {
        base
    }
}

pub(in crate::subagent) fn spawn_watcher(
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
        None,
        false,
        true,
    );
}

/// Like [`spawn_watcher`], but the watcher settles `wait` terminal once the
/// child outcome has been delivered (or when it replaces a duplicate watcher).
#[allow(clippy::too_many_arguments)]
pub(in crate::subagent) fn spawn_watcher_tracked(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
    wait: WaitHandle,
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
        Some(wait),
        false,
        true,
    );
}

/// Like [`spawn_watcher_tracked`], for `Role::Coordinator` spawns/resumes:
/// skips the fallback `<subagent state="completed">` wake if the coordinator
/// already delivered a `talk(kind="answer")` reply to `parent` since launch.
#[allow(clippy::too_many_arguments)]
pub(in crate::subagent) fn spawn_coordinator_watcher_tracked(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
    wait: WaitHandle,
) {
    spawn_watcher_inner(
        runtime,
        parent,
        child,
        agent,
        description,
        prompt_id,
        timeout,
        Some(escape_types::now_millis()),
        Some(wait),
        false,
        true,
    );
}

/// Watch a child/coordinator/sibling turn woken via `talk`, delivering its
/// final output if it finishes without sending an explicit `talk` reply back
/// to `parent`. Never replaces an active non-talk `subagent(...)` watcher, and
/// when `owns_child == false` (sibling Q&A) never interrupts or mutates the
/// sibling's durable outcome on timeout.
#[allow(clippy::too_many_arguments)]
pub(in crate::subagent) fn spawn_talk_reply_watcher(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    enqueued_ms: i64,
    timeout: Duration,
    owns_child: bool,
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
        None,
        true,
        owns_child,
    );
}

async fn has_peer_reply_since(
    runtime: &Runtime,
    parent: &str,
    child: &str,
    since_ms: i64,
    prompt_id: &str,
) -> bool {
    // Only an explicit `kind == "answer"` whose `replyTo` is absent or matches
    // `prompt_id`, OR any peer row directly carrying `replyTo == prompt_id`,
    // suppresses the fallback `<subagent state="completed">` wake; interim
    // progress `note` updates and answers to older questions must NEVER silence
    // the current question/coordinator's final report.
    let matches_reply =
        |source: Option<&str>, from: Option<&str>, kind: Option<&str>, reply_to: Option<&str>| {
            source == Some("peer")
                && from == Some(child)
                && (reply_to == Some(prompt_id) || (reply_to.is_none() && kind == Some("answer")))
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
                    msg.pointer("/metadata/replyTo").and_then(Value::as_str),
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
                let created = row
                    .pointer("/time/created")
                    .or_else(|| row.pointer("/payload/time/created"))
                    .and_then(Value::as_i64)
                    .unwrap_or(0);
                let kind_type = row.get("type").and_then(Value::as_str);
                let is_peer_row = kind_type == Some("peer")
                    || (kind_type == Some("synthetic")
                        && row
                            .pointer("/payload/metadata/source")
                            .and_then(Value::as_str)
                            == Some("peer"));
                created >= since_ms
                    && is_peer_row
                    && matches_reply(
                        Some("peer"),
                        row.pointer("/payload/metadata/from")
                            .or_else(|| row.pointer("/payload/from"))
                            .and_then(Value::as_str),
                        row.pointer("/payload/metadata/kind")
                            .or_else(|| row.pointer("/payload/kind"))
                            .and_then(Value::as_str),
                        row.pointer("/payload/metadata/replyTo")
                            .and_then(Value::as_str),
                    )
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
    wait: Option<WaitHandle>,
    is_talk_watcher: bool,
    owns_child: bool,
) {
    let Some(watcher_id) = ({
        let mut state = runtime.inner.subagents.lock().expect("subagent state");
        let key = (parent.clone(), child.clone());
        let blocked_by_existing = match state.active_watchers.get(&key) {
            Some((_, existing_prompt)) if existing_prompt == &prompt_id => true,
            Some((existing_id, _))
                if is_talk_watcher && !state.talk_watcher_ids.contains(existing_id) =>
            {
                true
            }
            _ => false,
        };
        if blocked_by_existing {
            None
        } else {
            let watcher_id = state.alloc_watcher_id();
            if let Some((old_id, _)) = state
                .active_watchers
                .insert(key, (watcher_id, prompt_id.clone()))
            {
                state.talk_watcher_ids.remove(&old_id);
            }
            if is_talk_watcher {
                state.talk_watcher_ids.insert(watcher_id);
            }
            Some(watcher_id)
        }
    }) else {
        tracing::debug!(
            parent = %parent,
            child = %child,
            is_talk_watcher,
            "watcher already active for child; skipping replacement"
        );
        if let Some(wait) = wait {
            // The existing watcher will deliver the result; this task only
            // settles the duplicate tool call's wait when the same prompt ends.
            tokio::spawn(async move {
                let outcome =
                    wait_for_delivery(&runtime, &child, &prompt_id, timeout, owns_child).await;
                settle_wait_from_outcome(&wait, &outcome);
            });
        }
        return;
    };

    tokio::spawn(async move {
        let outcome = wait_for_delivery(&runtime, &child, &prompt_id, timeout, owns_child).await;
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
                if owns_child {
                    persist_child_outcome(&runtime, &child, &outcome.0).await;
                }
            } else {
                deliver_subagent_result_with_persist(
                    &runtime,
                    &parent,
                    &child,
                    &agent,
                    &description,
                    outcome.clone(),
                    owns_child,
                )
                .await;
            }
        }
        if let Some(wait) = wait {
            settle_wait_from_outcome(&wait, &outcome);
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
            state.talk_watcher_ids.remove(&watcher_id);
        }
        runtime.inner.roster_wake.notify_waiters();
    });
}

async fn wait_for_delivery(
    runtime: &Runtime,
    child: &str,
    prompt_id: &str,
    timeout: Duration,
    owns_child: bool,
) -> (String, String, Option<String>) {
    match wait_child(runtime, child, prompt_id, Some(timeout), None).await {
        Ok((state, detail)) if state == "running" => {
            if owns_child {
                interrupt_timed_out(runtime, child, prompt_id).await;
                timeout_failure(child, timeout, &detail)
            } else {
                let (kind, elapsed, idle) = parse_timeout_detail(&detail);
                let reason = if kind == "wall_cap" {
                    format!("wall_cap after {}s", elapsed.unwrap_or(timeout.as_secs()))
                } else {
                    format!("timeout after {}s", timeout.as_secs())
                };
                let timing = match (elapsed, idle) {
                    (Some(elapsed), Some(idle)) => {
                        format!("; elapsed {elapsed}s, last progress {idle}s ago")
                    }
                    _ => String::new(),
                };
                let message = format!(
                    "sibling {child} did not reply within {}s ({kind}{timing}); sibling was left running because you do not own it.",
                    timeout.as_secs()
                );
                ("failed".to_owned(), message, Some(reason))
            }
        }
        Ok((state, text)) => (state, text, None),
        Err(error) => {
            let reason = error.message.clone();
            ("failed".to_owned(), reason.clone(), Some(reason))
        }
    }
}

fn settle_wait_from_outcome(wait: &WaitHandle, outcome: &(String, String, Option<String>)) {
    let status = match outcome.0.as_str() {
        "completed" => WaitStatus::Completed,
        "cancelled" => WaitStatus::Cancelled,
        _ => WaitStatus::Failed,
    };
    wait.settle(status, outcome.2.as_deref());
}

/// Reports a timeout whose budget was already consumed by the caller.
///
/// The foreground path interrupts the child itself, so the watcher only gives
/// the actor a bounded settle window and then delivers the single timeout
/// failure. It never waits another full timeout.
#[allow(clippy::too_many_arguments)]
pub(super) fn spawn_timeout_watcher(
    runtime: Runtime,
    parent: String,
    child: String,
    agent: String,
    description: String,
    prompt_id: String,
    timeout: Duration,
    detail: String,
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
            if let Some((old_id, _)) = state
                .active_watchers
                .insert(key, (watcher_id, prompt_id.clone()))
            {
                state.talk_watcher_ids.remove(&old_id);
            }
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
        let is_current = {
            let state = runtime.inner.subagents.lock().expect("subagent state");
            state
                .active_watchers
                .get(&(parent.clone(), child.clone()))
                .is_some_and(|(id, _)| *id == watcher_id)
        };
        if is_current {
            deliver_subagent_result_with_persist(
                &runtime,
                &parent,
                &child,
                &agent,
                &description,
                timeout_failure(&child, timeout, &detail),
                true,
            )
            .await;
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
            state.talk_watcher_ids.remove(&watcher_id);
        }
        runtime.inner.roster_wake.notify_waiters();
    });
}

/// Interrupts `child` when the parent's execution token is cancelled. It runs
/// detached from the tool future, which the turn loop drops on cancellation.
pub(super) fn spawn_cancel_guard(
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
    let _ = wait_child(runtime, child, prompt_id, Some(TIMEOUT_SETTLE_GRACE), None).await;
}

pub(super) fn timeout_failure(
    child: &str,
    timeout: Duration,
    detail: &str,
) -> (String, String, Option<String>) {
    let (kind, elapsed, idle) = parse_timeout_detail(detail);
    let reason = if kind == "wall_cap" {
        format!("wall_cap after {}s", elapsed.unwrap_or(timeout.as_secs()))
    } else {
        format!("timeout after {}s", timeout.as_secs())
    };
    let timing = match (elapsed, idle) {
        (Some(elapsed), Some(idle)) => format!("; elapsed {elapsed}s, last progress {idle}s ago"),
        _ => String::new(),
    };
    let message = format!(
        "subagent {child} timed out after {}s ({kind}{timing}). Prior context and file reads remain intact in {child}; resume with subagent(sessionID=\"{child}\", prompt=\"...\") instead of spawning a new session.",
        timeout.as_secs()
    );
    ("failed".to_owned(), message, Some(reason))
}
