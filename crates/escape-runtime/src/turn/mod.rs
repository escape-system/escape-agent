//! The turn loop: prompt promotion, streaming, tools, compaction and settlement.
//!
//! Durable message rows are written before the events that describe them. The
//! assistant message is appended once per step and rewritten at text end, tool
//! call, tool result and step end; deltas are never persisted.

use std::sync::Arc;

use escape_types::payload::{SessionInboxDelivered, SessionStatusUpdated};
use escape_types::{MessageId, SessionStatus};
use serde_json::Value;

use crate::runtime::{ActorHandle, CancelToken, Runtime, RuntimeError, TerminalState};

mod acp;
mod assistant;
pub(crate) mod budget;
pub(crate) mod compaction;
mod finalize;
mod mcp_bridge;
mod permissions;
mod pressure;
mod repetition;
mod request_envelope;
mod run;
mod session;
mod settle;
mod stall;
mod stats;
mod step_grants;
mod stream;
mod title;
mod tools;
mod types;
pub(crate) mod verify;

pub use mcp_bridge::is_orchestration_mcp_tool;
pub use permissions::tool_action;
pub(crate) use pressure::ContextPressure;
pub use session::{
    is_complex_root_restricted_tool, is_orchestrator_allowed_job_action,
    is_orchestrator_blocked_tool,
};
pub(crate) use tools::{current_tool_call_id, report_tool_progress, scope_tool_call_id};
pub(crate) use types::{PendingToolCall, ToolOutcome};

use stats::TurnStats;
use types::ExecutionOutcome;

/// `session.execution.step_extended` — published once per granted extension.
///
/// Runtime-local on purpose: `escape-types` owns the upstream wire catalog and this
/// event is our observability for a turn that outlived `agent.steps`, so it
/// must not pretend to be an upstream payload. `steps` is the size of this
/// grant, `totalSteps` the cap after it, `grantIndex` the 1-based grant ordinal
/// and `reason` the policy rule that granted it. See `docs/29-step-budget.md`.
///
/// This event is the durable projection of the grant: `steps` is what
/// [`step_grants::replay`] sums back into the effective cap at `run_steps`
/// entry, so a restart rebuilds the budget from the log instead of resetting it
/// to `agent.steps`. It must stay a replayable record: `steps` is required and
/// must be positive, and `totalSteps` is derivable from the initial cap plus the
/// preceding grants.
#[derive(Debug, serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionExecutionStepExtended {
    #[serde(rename = "sessionID")]
    session_id: String,
    steps: usize,
    total_steps: usize,
    grant_index: usize,
    reason: &'static str,
}

impl escape_types::payload::EventPayload for SessionExecutionStepExtended {
    const TYPE: &'static str = "session.execution.step_extended";
    const DURABLE: bool = true;
    const VERSION: u32 = 1;
}

/// Whether an existing transcript row is a materialised-but-undelivered peer
/// message that still owes a delivery.
///
/// `Store::enqueue_materialized` (used by `talk` and `session_write`) commits
/// the transcript row at admission time with `metadata.delivered = false` and
/// `metadata.inboxID = <inbox id>`, so the row is readable in history before
/// any turn serves it. Such a row is *not* a doorbell: its delivery marker
/// must still flip and its text must still reach the model.
fn is_undelivered_materialized(row: &Value, inbox_id: &str) -> bool {
    let metadata = row.get("metadata");
    metadata
        .and_then(|metadata| metadata.get("inboxID"))
        .and_then(Value::as_str)
        == Some(inbox_id)
        && metadata
            .and_then(|metadata| metadata.get("delivered"))
            .and_then(Value::as_bool)
            != Some(true)
}

/// Retires an inbox row whose transcript message already exists.
///
/// Two shapes reach here and they must be told apart:
///
/// * A **materialised, not yet delivered** peer message
///   ([`is_undelivered_materialized`]). The turn must run and the row must be
///   flipped to `delivered`, so it goes through [`escape_store::Store::promote_inbox`],
///   which consumes the doorbell and marks the existing row in place —
///   preserving its admission-time `seq`.
/// * **Anything else** (a host that materialised its own message, or an
///   already-delivered row) is a pure doorbell: consume it without touching
///   the message, so a delivered peer row is never repainted as cancelled.
///   The sentinel `Some(Value::Null)` tells [`begin_execution`] to proceed.
async fn retire_existing_message(
    store: &escape_store::Store,
    session: &str,
    inbox_id: &str,
    existing: Value,
) -> Result<Option<Value>, RuntimeError> {
    if !is_undelivered_materialized(&existing, inbox_id) {
        store.consume_inbox(session, inbox_id).await?;
        return Ok(Some(Value::Null));
    }
    match store.promote_inbox(session, inbox_id).await? {
        Some(delivered) => Ok(Some(delivered)),
        // The inbox row vanished between the read and the promote: a
        // concurrent drain already delivered it, so this execution owes
        // nothing. `None` is the documented "skip this item" answer.
        None => Ok(None),
    }
}

/// Promotes one inbox row unless the host already wrote the message; a row
/// that already exists is consumed as a doorbell and reported as the sentinel
/// `Some(Value::Null)`.
async fn begin_execution(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    inbox_id: &str,
    handle: &Arc<ActorHandle>,
) -> Result<bool, RuntimeError> {
    // Some hosts materialise the user row themselves before notifying. When the
    // row exists, the inbox entry is only a doorbell: consume it instead of
    // failing on the primary-key conflict.
    let promoted = promote_inbox_row(&runtime.inner.config.store, session, inbox_id).await?;
    if promoted.is_none() {
        return Ok(false);
    }
    runtime
        .emit(
            session,
            directory,
            SessionInboxDelivered {
                session_id: Runtime::session_id(session),
                inbox_id: MessageId::from_wire(inbox_id.to_owned()),
            },
        )
        .await?;
    runtime
        .inner
        .config
        .store
        .mark_session_busy(session, escape_types::now_millis())
        .await?;
    // From this commit onward the session is durably busy: every exit from this
    // function must publish the terminal pair, including the actor failure path
    // that fires when an `Err` escapes the drain loop.
    handle.terminal.begin(true);
    runtime
        .emit(
            session,
            directory,
            SessionStatusUpdated {
                session_id: Runtime::session_id(session),
                status: SessionStatus::Busy,
            },
        )
        .await?;
    runtime
        .emit(
            session,
            directory,
            escape_types::payload::SessionExecutionStarted {
                session_id: Runtime::session_id(session),
            },
        )
        .await?;
    Ok(true)
}

async fn promote_inbox_row(
    store: &escape_store::Store,
    session: &str,
    id: &str,
) -> Result<Option<Value>, RuntimeError> {
    if let Some(existing) = store.get_message(session, id).await? {
        return retire_existing_message(store, session, id, existing).await;
    }
    match store.promote_inbox(session, id).await {
        Ok(promoted) => Ok(promoted),
        Err(error) => match store.get_message(session, id).await? {
            Some(existing) => retire_existing_message(store, session, id, existing).await,
            None => Err(error.into()),
        },
    }
}

pub(crate) async fn run_execution(
    runtime: &Runtime,
    session: &str,
    item: &Value,
    cancel: &Arc<CancelToken>,
    handle: &Arc<ActorHandle>,
) -> Result<(), RuntimeError> {
    let info_value = runtime
        .inner
        .config
        .store
        .get_session(session)
        .await?
        .ok_or_else(|| RuntimeError::SessionNotFound(session.to_owned()))?;
    let info = Runtime::parse_session(&info_value)?;
    let directory = info.location.directory.clone();
    let Some(inbox_id) = item.get("id").and_then(Value::as_str) else {
        return Ok(());
    };

    if !begin_execution(runtime, session, &directory, inbox_id, handle).await? {
        return Ok(());
    }
    runtime.ensure_turn_mission(session, item).await;
    runtime.prime_progress_links(session).await;
    runtime.note_progress_from(session, None, "turn");
    runtime.mark_retry_attempt_executing(session);
    runtime
        .inner
        .subagents
        .lock()
        .expect("subagent state")
        .clear_queue_ids_seen(session);

    let mut turn = match runtime.resolve_turn_with_tools(&info, &directory, false) {
        Ok(turn) => turn,
        Err(error) => {
            runtime
                .settle(
                    session,
                    &directory,
                    ExecutionOutcome::Failed(error.structured()),
                    &handle.terminal,
                    cancel,
                )
                .await?;
            return Ok(());
        }
    };
    if let Err(error) = runtime
        .refresh_instructions(session, &mut turn, &info, handle)
        .await
    {
        runtime
            .settle(
                session,
                &directory,
                ExecutionOutcome::Failed(error.structured()),
                &handle.terminal,
                cancel,
            )
            .await?;
        return Ok(());
    }
    if let Some(harness) = runtime.harness_turn_hook_for_ref(&turn.model_ref) {
        return settle_harness_execution(runtime, session, &info, &turn, harness, cancel, handle)
            .await;
    }

    let mut stats = TurnStats::default();
    let outcome = runtime
        .run_steps(session, &mut turn, cancel, &mut stats)
        .await;
    // Clear the live step counter here, not inside `run_steps`: the loop body
    // has many `?` early returns, so any epilogue inside it is bypassable.
    // This is the single point every `run_steps` exit flows through.
    runtime.reset_step_budget(session);
    runtime
        .inner
        .subagents
        .lock()
        .expect("subagent state")
        .clear_queue_ids_seen(session);
    let outcome = outcome?;
    let answered = matches!(
        outcome,
        ExecutionOutcome::Succeeded | ExecutionOutcome::StepLimited { .. }
    );
    if answered {
        title::maybe_generate(
            runtime,
            &info,
            &turn.model_ref,
            &turn.model,
            &directory,
            cancel,
        )
        .await;
    }
    runtime
        .settle(session, &directory, outcome, &handle.terminal, cancel)
        .await?;
    Ok(())
}

async fn settle_harness_execution(
    runtime: &Runtime,
    session: &str,
    info: &escape_types::SessionInfo,
    turn: &types::ResolvedTurn,
    harness: Arc<dyn crate::runtime::HarnessTurnHook>,
    cancel: &Arc<CancelToken>,
    handle: &Arc<ActorHandle>,
) -> Result<(), RuntimeError> {
    let outcome = runtime
        .run_harness_turn(session, info, turn, harness, cancel)
        .await;
    runtime.reset_step_budget(session);
    runtime
        .inner
        .subagents
        .lock()
        .expect("subagent state")
        .clear_queue_ids_seen(session);
    let outcome = outcome?;
    let answered = matches!(
        outcome,
        ExecutionOutcome::Succeeded | ExecutionOutcome::StepLimited { .. }
    );
    if answered {
        title::maybe_generate(
            runtime,
            info,
            &turn.model_ref,
            &turn.model,
            &turn.directory,
            cancel,
        )
        .await;
    }
    runtime
        .settle(session, &turn.directory, outcome, &handle.terminal, cancel)
        .await
}

impl Runtime {
    /// Creates/reuses the root session's active mission on turn start.
    ///
    /// Child turns do not open epochs on their own; they share the root
    /// mission. The objective comes from the prompt payload text, falling back
    /// to the session title.
    pub(crate) async fn ensure_turn_mission(&self, session: &str, item: &Value) {
        let root = self.session_root_id(session).await;
        if root != session {
            return;
        }
        let objective = item
            .pointer("/payload/text")
            .and_then(Value::as_str)
            .map(str::to_owned);
        if let Err(error) = self
            .ensure_active_mission(session, objective.as_deref())
            .await
        {
            tracing::warn!(session = %session, %error, "failed to ensure active mission at turn start");
        }
    }

    /// Ensures a mission exists before a tool call (including policy checks and
    /// mutation/verification ledger writes) for any session in the tree.
    pub(crate) async fn ensure_tool_mission(&self, session: &str) {
        if matches!(self.active_mission(session).await, Ok(Some(_))) {
            return;
        }
        let root = self.session_root_id(session).await;
        let title = self
            .inner
            .config
            .store
            .get_session(&root)
            .await
            .ok()
            .flatten()
            .and_then(|session| {
                session
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            });
        if let Err(error) = self.ensure_active_mission(&root, title.as_deref()).await {
            tracing::warn!(session = %session, %error, "failed to ensure active mission before tool call");
        }
    }

    /// Derived per-repository unverified ledger state for the session tree.
    /// Shared by mission HTTP responses and checkpoint state.
    pub async fn mission_unverified_states(
        &self,
        session_id: &str,
    ) -> Vec<crate::mission::MissionRepoState> {
        self.derived_unverified_states(session_id)
            .await
            .into_iter()
            .map(|state| crate::mission::MissionRepoState {
                repo_root: state.repo_root,
                snapshot_hash: state.snapshot_hash,
                dirty_files: state.files,
                unverified_files: state.unverified_files,
                failed_verifications: state.failed_verifications,
            })
            .collect()
    }

    /// Terminal repair after an error escaped the drain loop.
    ///
    /// The turn died before `settle` could run, so two things are missing: the
    /// assistant/tool rows the step left open, and the terminal event pair.
    /// Repair the rows first (durable), then publish `session.idle` and
    /// `session.execution.failed` — in that order, matching [`settle`] — so a
    /// consumer never sees a terminal execution event for a still-busy session.
    ///
    /// Idempotent with a settle that already ran: the shared [`TerminalState`]
    /// guard suppresses duplicate `session.idle` / `execution.*` publications
    /// and a fully settled turn has no open rows to repair.
    pub(crate) async fn finalize_actor_failure(
        &self,
        session: &str,
        error: &RuntimeError,
        terminal: &TerminalState,
    ) {
        let directory = match self.inner.config.store.get_session(session).await {
            Ok(Some(value)) => value
                .pointer("/location/directory")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            Ok(None) => String::new(),
            Err(lookup) => {
                tracing::warn!(session = %session, error = %lookup, "actor failure: session lookup failed");
                String::new()
            }
        };
        if let Err(repair) = self.repair_open_turn_rows(session).await {
            tracing::error!(
                session = %session,
                error = %repair,
                "actor failure: could not repair the rows left open by the stopped turn"
            );
        }
        if !terminal.is_owed() {
            return;
        }
        self.note_observer_execution(session, true).await;
        let structured = error.structured();
        let now = escape_types::now_millis();
        if let Err(idle) = self
            .publish_idle_terminal(
                session,
                &directory,
                now,
                "failed",
                "failed",
                Some(&structured),
                None,
                terminal,
            )
            .await
        {
            // No committed idle row means the busy flag may still be set and no
            // terminal can be published ahead of it.
            tracing::error!(session = %session, error = %idle, "actor failure: session.idle was not published");
            return;
        }
        if let Err(failed) = self
            .publish_outcome_terminal(
                session,
                &directory,
                ExecutionOutcome::Failed(structured),
                terminal,
            )
            .await
        {
            tracing::error!(session = %session, error = %failed, "actor failure: session.execution.failed was not published");
        }
        #[cfg(feature = "profile")]
        escape_alloc::flush_profile_thread();
    }
}
