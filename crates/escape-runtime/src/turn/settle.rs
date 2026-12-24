use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use escape_jobs::{JobKind, JobScheduleSpec, NewJob};
use escape_store::{MissionRow, NewMessage, PlanNodeRow};
use escape_types::payload::{
    SessionExecutionFailed, SessionExecutionInterrupted, SessionExecutionStepLimit,
    SessionExecutionSucceeded, SessionIdle, SessionStatusUpdated,
};
use escape_types::{InterruptReason, MessageId, SessionStatus};
use serde_json::{Map, Value, json};

use crate::runtime::{CancelToken, Runtime, RuntimeError, TerminalState};

use super::types::ExecutionOutcome;

/// Bounded crash-loop cap on automatic step-limit continuations per mission.
const MAX_MISSION_STEP_LIMIT_CONTINUES: usize = 3;
/// Delay before a step-limit continuation prompt fires (lets settle finish).
const MISSION_STEP_LIMIT_DELAY_MS: u64 = 1_500;
/// Label shared with boot recovery so a live continuation suppresses duplicate
/// `resume:` scheduling after a restart.
const MISSION_CONTINUE_LABEL: &str = "runtime:mission_resume";

fn step_limit_continue_prompt(
    mission: &MissionRow,
    checkpoint_id: &str,
    nodes: &[PlanNodeRow],
) -> String {
    let open: Vec<&PlanNodeRow> = nodes
        .iter()
        .filter(|node| super::budget::plan_node_is_open(&node.status))
        .collect();
    let mut prompt = format!(
        "[Step Budget Continuation] Mission {} reached its step cap; durable checkpoint \
         {checkpoint_id} (trigger step_limit) records the committed state.\nObjective: {}\n",
        mission.id, mission.objective
    );
    if let Some(node) = open
        .iter()
        .find(|node| node.status == "in_progress")
        .or_else(|| open.iter().find(|node| node.status == "ready"))
        .or_else(|| open.first())
    {
        let _ = writeln!(
            prompt,
            "Current plan node: {} ({}) — {}.",
            node.id, node.status, node.title
        );
    }
    prompt.push_str(
        "Resume from the durable transcript and mission ledger without re-executing committed \
         tool calls. Continue the remaining plan work, verify it, and finish.",
    );
    prompt
}

/// Lowercase wire value of an [`InterruptReason`] (`user`, `shutdown`,
/// `superseded`, `inactivity`), used for the durable `session_v2.idle_reason`.
fn interrupt_reason_str(reason: InterruptReason) -> &'static str {
    match reason {
        InterruptReason::User => "user",
        InterruptReason::Shutdown => "shutdown",
        InterruptReason::Superseded => "superseded",
        InterruptReason::Inactivity => "inactivity",
    }
}

impl Runtime {
    #[allow(clippy::too_many_lines)]
    pub(super) async fn settle(
        &self,
        session: &str,
        directory: &str,
        mut outcome: ExecutionOutcome,
        terminal: &TerminalState,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), RuntimeError> {
        let should_check_goal = matches!(
            outcome,
            ExecutionOutcome::Succeeded | ExecutionOutcome::StepLimited { .. }
        );
        match &outcome {
            ExecutionOutcome::Failed(error) => {
                if !terminal.outcome_published()
                    && !terminal.idle_published()
                    && !cancel.is_cancelled()
                    && self
                        .maybe_schedule_transient_retry(session, directory, error)
                        .await
                        .is_some()
                {
                    if !cancel.is_cancelled() {
                        terminal.mark_idle();
                        terminal.mark_outcome();
                        #[cfg(feature = "profile")]
                        escape_alloc::flush_profile_thread();
                        return Ok(());
                    }
                    // Interrupt raced with scheduling the auto-retry job; cancel
                    // it immediately and settle cleanly as interrupted.
                    let _ = self.cancel_pending_retry(session).await;
                    outcome = ExecutionOutcome::Interrupted(cancel.reason());
                } else if cancel.is_cancelled() {
                    outcome = ExecutionOutcome::Interrupted(cancel.reason());
                }
                self.note_observer_execution(
                    session,
                    matches!(outcome, ExecutionOutcome::Failed(_)),
                )
                .await;
                self.clear_retry_state(session);
            }
            ExecutionOutcome::Interrupted(_) => {
                self.clear_retry_state(session);
                self.note_observer_execution(session, false).await;
            }
            ExecutionOutcome::Succeeded | ExecutionOutcome::StepLimited { .. } => {
                self.clear_retry_state(session);
            }
        }
        let now = escape_types::now_millis();
        // The *stored* outcome is the honest internal literal `step_limit`
        // (a completed turn whose step budget ended it), while the *wire*
        // terminal stays `session.execution.succeeded` and the idle message
        // keeps the literal `succeeded`: `SessionOutcome` has exactly three
        // literals, so a fourth one on a wire event/message would break the
        // generated-types contract. `escape_types::SessionInfo` reads an unknown
        // stored outcome as absent instead of failing, which is what lets the
        // next execution of this session parse at all.
        let (stored, name, error, reason) = match &outcome {
            ExecutionOutcome::Succeeded => ("succeeded", "succeeded", None, None),
            ExecutionOutcome::StepLimited { .. } => ("step_limit", "succeeded", None, None),
            ExecutionOutcome::Failed(error) => ("failed", "failed", Some(error.clone()), None),
            ExecutionOutcome::Interrupted(reason) => (
                "interrupted",
                "interrupted",
                None,
                Some(interrupt_reason_str(*reason)),
            ),
        };
        // A step-limited answer keeps the step-limit grammar as its reason;
        // the store persists it next to the `step_limit` outcome.
        let reason = match &outcome {
            ExecutionOutcome::StepLimited { steps } => {
                Some(escape_types::step_limit_reason(*steps))
            }
            _ => reason.map(str::to_owned),
        };
        // Hoisted out of the variant before `publish_outcome_terminal` consumes
        // the outcome. The qualifier is emitted only with the first terminal.
        let step_limit = match &outcome {
            ExecutionOutcome::StepLimited { steps } => Some(*steps),
            _ => None,
        };
        // The idle row and its event are committed/published before the outcome
        // event, so a crash between them leaves a session without an
        // `execution.*` terminal rather than a terminal followed by a busy row.
        self.publish_idle_terminal(
            session,
            directory,
            now,
            stored,
            name,
            error.as_ref(),
            reason.as_deref(),
            terminal,
        )
        .await?;
        let first_outcome = !terminal.outcome_published();
        self.publish_outcome_terminal(session, directory, outcome, terminal)
            .await?;
        // The qualifier is published strictly after the terminal event is
        // durable, so its sequence number orders it after `succeeded`. Guarded
        // by the same idempotency flag as the terminal itself.
        if first_outcome && let Some(steps) = step_limit {
            self.emit(
                session,
                directory,
                SessionExecutionStepLimit {
                    session_id: session.to_owned(),
                    steps,
                },
            )
            .await?;
            // A step-limited turn is not a failure, so the arms above skip it
            // and a timer tick would never evaluate a now-idle root: by this
            // point the idle row says `step limit reached after N steps` and
            // nothing else is busy, pending or overdue. Wake the observer
            // through the same host-flag path the failure/interruption arms
            // use, after the idle commit above, so the next pass renders that
            // reason. `HostFlag` has no step-limit variant on purpose (it is a
            // `Copy` enum with an exhaustive match); the two waking flags only
            // set `pending_wake` and `last_activity_ms`
            // (`escape-observer/src/engine/run.rs:75-78`), so no observer state
            // records this as an interruption. A granted turn never gets here:
            // a grant continues the loop instead of returning `StepLimited`.
            self.note_observer_execution(session, false).await;
            self.handle_step_limit_checkpoint(session, directory, steps)
                .await;
        }
        if first_outcome && should_check_goal {
            let root = self.session_root_id(session).await;
            if root == session {
                // A step-limited turn writes its own `step_limit` checkpoint
                // (the continuation anchor); do not also write `turn.settle`.
                if step_limit.is_none()
                    && let Err(error) = self.write_checkpoint(session, "turn.settle", None).await
                {
                    tracing::warn!(session = %session, %error, "failed to write turn.settle checkpoint");
                }
                if let Err(error) = self.sync_mission_from_goal(session).await {
                    tracing::warn!(session = %session, %error, "failed to sync mission from goal status");
                }
            }
        }
        if should_check_goal {
            self.spawn_post_settle_goal_check(session);
        }
        // Turn boundary: when allocation profiling is compiled in, commit the
        // settling thread's local histogram so snapshots include the turn.
        #[cfg(feature = "profile")]
        escape_alloc::flush_profile_thread();
        Ok(())
    }

    /// Writes the durable `"step_limit"` checkpoint and, when a job conveyor is
    /// attached and an active mission exists, schedules one bounded idempotent
    /// `JobKind::Prompt` continuation keyed
    /// `continue:{mission_id}:{checkpoint_id}` in `mission_delivery`.
    ///
    /// Without a conveyor (or when the per-mission cap is reached) the turn
    /// still yields visibly through the durable `session.execution.step_limit`
    /// qualifier and checkpoint; the cap is never a silent cutoff.
    async fn handle_step_limit_checkpoint(&self, session: &str, directory: &str, steps: u64) {
        let step = u32::try_from(steps).ok();
        let checkpoint = match self.write_checkpoint(session, "step_limit", step).await {
            Ok(checkpoint) => checkpoint,
            Err(error) => {
                tracing::warn!(session = %session, %error, "failed to write step_limit checkpoint");
                return;
            }
        };
        let Some(jobs) = self.jobs() else {
            return;
        };
        let mission = match self.active_mission(session).await {
            Ok(Some(mission)) => mission,
            Ok(None) => return,
            Err(error) => {
                tracing::warn!(session = %session, %error, "failed to resolve mission for step-limit continuation");
                return;
            }
        };
        let prefix = format!("continue:{}:", mission.id);
        match self.inner.config.store.count_delivery_prefix(&prefix).await {
            Ok(count) if count >= MAX_MISSION_STEP_LIMIT_CONTINUES => {
                tracing::warn!(
                    session = %session,
                    mission = %mission.id,
                    count,
                    "mission step-limit continuation cap reached; yielding visibly"
                );
                return;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(session = %session, %error, "failed to count step-limit continuations");
                return;
            }
        }
        let key = format!("continue:{}:{}", mission.id, checkpoint.id.as_str());
        let claimed = match self
            .inner
            .config
            .store
            .claim_delivery(
                &key,
                &mission.id,
                "out",
                Some(session),
                checkpoint.id.as_str(),
                escape_types::now_millis(),
            )
            .await
        {
            Ok(claimed) => claimed,
            Err(error) => {
                tracing::warn!(session = %session, %error, "failed to claim step-limit continuation");
                return;
            }
        };
        if !claimed {
            return;
        }
        let nodes = self.list_plan_nodes(&mission.id).await.unwrap_or_default();
        let prompt = step_limit_continue_prompt(&mission, checkpoint.id.as_str(), &nodes);
        let reason = format!("Mission step-limit continuation ({key})");
        let result = jobs
            .enqueue(
                "prompt".to_owned(),
                NewJob {
                    kind: JobKind::Prompt,
                    command: String::new(),
                    cwd: PathBuf::from(directory),
                    priority: 100,
                    owner_session: Some(session.to_owned()),
                    notify_session_id: Some(session.to_owned()),
                    notify_on_finish: false,
                    prompt: Some(prompt),
                    reason: Some(reason),
                    label: Some(MISSION_CONTINUE_LABEL.to_owned()),
                    tree_rev: None,
                    depends_on: Vec::new(),
                    hold: false,
                    schedule: Some(JobScheduleSpec {
                        delay_ms: Some(MISSION_STEP_LIMIT_DELAY_MS),
                        ..JobScheduleSpec::default()
                    }),
                },
            )
            .await;
        if let Err(error) = result {
            tracing::warn!(
                session = %session,
                mission = %mission.id,
                key = %key,
                %error,
                "failed to schedule mission step-limit continuation"
            );
        }
    }

    /// Writes the idle row, then publishes `session.idle` and
    /// `session.status{idle}`.
    ///
    /// `stored` is the internal `session_v2.idle_outcome` literal (it may be
    /// `step_limit`, which the wire does not know); `name` is the wire literal
    /// for the persisted idle message. Both are written in the same step, so the
    /// durable row and the transcript can never disagree about *that* a turn
    /// settled — only about the internal qualifier.
    ///
    /// Idempotent: the terminal guard records that the pair was published so a
    /// later recovery pass (the actor failure path) does not duplicate the
    /// ephemeral events.
    // Settle helper: the flat parameter list mirrors the persisted idle row and
    // its event fields one-for-one; grouping it into a struct would only add
    // ceremony at the two call sites.
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn publish_idle_terminal(
        &self,
        session: &str,
        directory: &str,
        now: i64,
        stored: &str,
        name: &str,
        error: Option<&escape_types::StructuredError>,
        reason: Option<&str>,
        terminal: &TerminalState,
    ) -> Result<(), RuntimeError> {
        if terminal.idle_published() {
            return Ok(());
        }
        self.inner
            .config
            .store
            .mark_session_idle_with_reason(session, now, stored, reason)
            .await?;
        let mut idle = Map::new();
        idle.insert("time".to_owned(), json!({ "created": now }));
        idle.insert("outcome".to_owned(), Value::String(name.to_owned()));
        if let Some(error) = error {
            idle.insert(
                "error".to_owned(),
                serde_json::to_value(error).expect("structured error is serializable"),
            );
        }
        let idle_id = MessageId::new();
        self.inner
            .config
            .store
            .append_message(NewMessage {
                id: idle_id.as_str().to_owned(),
                session_id: session.to_owned(),
                kind: "idle".to_owned(),
                data: Value::Object(idle),
                time_created: now,
            })
            .await?;
        self.emit(
            session,
            directory,
            SessionIdle {
                session_id: Runtime::session_id(session),
            },
        )
        .await?;
        self.emit(
            session,
            directory,
            SessionStatusUpdated {
                session_id: Runtime::session_id(session),
                status: SessionStatus::Idle,
            },
        )
        .await?;
        terminal.mark_idle();
        Ok(())
    }

    /// Publishes the `session.execution.*` outcome exactly once per turn.
    pub(super) async fn publish_outcome_terminal(
        &self,
        session: &str,
        directory: &str,
        outcome: ExecutionOutcome,
        terminal: &TerminalState,
    ) -> Result<(), RuntimeError> {
        if terminal.outcome_published() {
            return Ok(());
        }
        match outcome {
            // A step-limited turn keeps the same wire terminal as a voluntary
            // stop; the qualifier is `session.execution.step_limit`, emitted by
            // `settle` after this event is durable.
            ExecutionOutcome::Succeeded | ExecutionOutcome::StepLimited { .. } => {
                self.emit(
                    session,
                    directory,
                    SessionExecutionSucceeded {
                        session_id: Runtime::session_id(session),
                    },
                )
                .await?;
            }
            ExecutionOutcome::Failed(error) => {
                self.emit(
                    session,
                    directory,
                    SessionExecutionFailed {
                        session_id: Runtime::session_id(session),
                        error,
                    },
                )
                .await?;
            }
            ExecutionOutcome::Interrupted(reason) => {
                self.emit(
                    session,
                    directory,
                    SessionExecutionInterrupted {
                        session_id: Runtime::session_id(session),
                        reason,
                    },
                )
                .await?;
            }
        }
        terminal.mark_outcome();
        Ok(())
    }

    /// Closes every assistant/tool/compaction row the crashed turn left open,
    /// reusing the boot-recovery repair so the two paths cannot drift.
    pub(super) async fn repair_open_turn_rows(&self, session: &str) -> Result<(), RuntimeError> {
        for message in self.list_all_messages(session).await? {
            let repaired = match message.get("type").and_then(Value::as_str) {
                Some("assistant") => self.repair_assistant(&message).await?,
                Some("compaction") => crate::recover::repair_compaction(&message),
                _ => None,
            };
            let Some(body) = repaired else {
                continue;
            };
            let id = message
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default();
            self.inner
                .config
                .store
                .update_message(session, id, body)
                .await?;
        }
        Ok(())
    }
}
