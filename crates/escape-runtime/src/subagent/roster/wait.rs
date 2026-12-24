use std::collections::HashSet;
use std::time::Duration;

use escape_tools::ToolError;
use serde_json::Value;
use tokio_util::sync::CancellationToken;

use crate::runtime::Runtime;
use crate::subagent::tree::{load_node, runtime_error, store_error};

use super::MAX_ROSTER_WAIT_SECONDS;
use super::inbox::check_inbox_wake;
use super::scope::{evaluate_roster_children, has_busy_harness_child, snapshot_busy_scope};

const ROSTER_SAFETY_POLL: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum WakeReason {
    Immediate,
    NoActiveChildren,
    Inbox,
    ChildSettled,
    AllSettled,
    Timeout,
}

impl WakeReason {
    pub(super) const fn as_str(self) -> &'static str {
        match self {
            Self::Immediate => "immediate",
            Self::NoActiveChildren => "no_active_children",
            Self::Inbox => "inbox",
            Self::ChildSettled => "child_settled",
            Self::AllSettled => "all_settled",
            Self::Timeout => "timeout",
        }
    }
}

pub(super) struct WaitOutcome {
    pub(super) reason: WakeReason,
    pub(super) settled_ids: Vec<String>,
}

pub(super) struct RosterArgs {
    pub(super) wait_seconds: u64,
    pub(super) wait_all: bool,
    pub(super) include_completed: bool,
    pub(super) target_ids: Option<HashSet<String>>,
}

pub(super) fn parse_roster_args(input: &Value) -> RosterArgs {
    let wait_seconds = input
        .get("wait_seconds")
        .and_then(Value::as_u64)
        .unwrap_or(0)
        .min(MAX_ROSTER_WAIT_SECONDS);
    let wait_all = input
        .get("wait_all")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let include_completed = input
        .get("include_completed")
        .and_then(Value::as_bool)
        .unwrap_or(true);
    let target_ids = input
        .get("session_ids")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .collect::<HashSet<String>>()
        })
        .filter(|set| !set.is_empty());
    RosterArgs {
        wait_seconds,
        wait_all,
        include_completed,
        target_ids,
    }
}

pub(super) async fn resolve_roster_wait(
    runtime: &Runtime,
    caller: &str,
    args: &RosterArgs,
    cancel: Option<&CancellationToken>,
) -> Result<(WaitOutcome, bool), ToolError> {
    let wait_seconds = args.wait_seconds;
    let wait_all = args.wait_all;
    let target_ids = args.target_ids.as_ref();
    if wait_seconds == 0 {
        return Ok((
            WaitOutcome {
                reason: WakeReason::Immediate,
                settled_ids: Vec::new(),
            },
            false,
        ));
    }
    if runtime.is_harness_session_active(caller)
        && has_busy_harness_child(runtime, caller, target_ids).await
    {
        return Ok((
            WaitOutcome {
                reason: WakeReason::Immediate,
                settled_ids: Vec::new(),
            },
            true,
        ));
    }
    let outcome = wait_for_roster_event(
        runtime,
        caller,
        Duration::from_secs(wait_seconds),
        wait_all,
        target_ids,
        cancel,
    )
    .await?;
    Ok((outcome, false))
}

async fn wait_for_roster_event(
    runtime: &Runtime,
    caller: &str,
    timeout: Duration,
    wait_all: bool,
    target_ids: Option<&HashSet<String>>,
    cancel: Option<&CancellationToken>,
) -> Result<WaitOutcome, ToolError> {
    let store = &runtime.inner.config.store;
    let caller_node = load_node(runtime, caller).await?;
    let coordinator_parent = (caller_node.role == escape_subagents::Role::Coordinator)
        .then(|| caller_node.parent_id.clone())
        .flatten();
    let scope =
        snapshot_busy_scope(runtime, caller, coordinator_parent.as_deref(), target_ids).await?;
    let busy_ids = &scope.watched;
    let suppress = (!busy_ids.is_empty()).then_some(busy_ids);
    if let Ok(inbox) = store.list_inbox(caller).await
        && check_inbox_wake(
            runtime,
            caller,
            &inbox,
            wait_all,
            suppress,
            &scope.all_active,
        )
    {
        return Ok(WaitOutcome {
            reason: WakeReason::Inbox,
            settled_ids: Vec::new(),
        });
    }
    if busy_ids.is_empty() {
        return Ok(WaitOutcome {
            reason: WakeReason::NoActiveChildren,
            settled_ids: Vec::new(),
        });
    }
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        if runtime.inner.shutdown.is_cancelled() {
            return Err(runtime_error(&crate::RuntimeError::Shutdown));
        }
        if cancel.is_some_and(CancellationToken::is_cancelled) {
            return Err(runtime_error(&crate::RuntimeError::Cancelled));
        }
        // Register notification before reading SQLite so concurrent transitions cannot be missed.
        let notified = runtime.inner.roster_wake.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        let (settled_ids, reason) = evaluate_roster_children(
            runtime,
            caller,
            coordinator_parent.as_deref(),
            busy_ids,
            wait_all,
        )
        .await?;
        if let Some(reason) = reason {
            return Ok(WaitOutcome {
                reason,
                settled_ids,
            });
        }
        let inbox = store
            .list_inbox(caller)
            .await
            .map_err(|error| store_error(&error))?;
        if check_inbox_wake(
            runtime,
            caller,
            &inbox,
            wait_all,
            suppress,
            &scope.all_active,
        ) {
            return Ok(WaitOutcome {
                reason: WakeReason::Inbox,
                settled_ids,
            });
        }

        let now = tokio::time::Instant::now();
        if now >= deadline {
            return Ok(WaitOutcome {
                reason: WakeReason::Timeout,
                settled_ids,
            });
        }
        wait_next_tick(runtime, cancel, &mut notified, deadline, now).await?;
    }
}

async fn wait_next_tick(
    runtime: &Runtime,
    cancel: Option<&CancellationToken>,
    notified: &mut std::pin::Pin<&mut tokio::sync::futures::Notified<'_>>,
    deadline: tokio::time::Instant,
    now: tokio::time::Instant,
) -> Result<(), ToolError> {
    let sleep_dur = deadline
        .saturating_duration_since(now)
        .min(ROSTER_SAFETY_POLL);
    tokio::select! {
        biased;
        () = runtime.inner.shutdown.cancelled() => {
            Err(runtime_error(&crate::RuntimeError::Shutdown))
        }
        () = async {
            if let Some(token) = cancel {
                token.cancelled().await;
            } else {
                std::future::pending::<()>().await;
            }
        } => {
            Err(runtime_error(&crate::RuntimeError::Cancelled))
        }
        () = notified => Ok(()),
        () = tokio::time::sleep(sleep_dur) => Ok(()),
    }
}
