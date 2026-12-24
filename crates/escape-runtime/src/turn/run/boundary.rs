use std::sync::Arc;

use escape_types::payload::CompactionTrigger;

use crate::runtime::{CancelToken, Runtime, RuntimeError};
use crate::tokens;

use super::super::SessionExecutionStepExtended;
use super::super::budget;
use super::super::compaction;
use super::super::types::{ExecutionOutcome, ResolvedTurn};
use super::MAX_AUTO_COMPACTIONS_PER_TURN;
use super::state::{RunState, StepControl};

impl Runtime {
    /// Runs the loop top for one step: observer grants, step publication,
    /// boundary steering and compaction, threshold auto-compaction, and the
    /// context-pressure reminder.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn run_iteration_setup(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        cancel: &Arc<CancelToken>,
        state: &mut RunState,
    ) -> Result<StepControl<Option<String>>, RuntimeError> {
        // Recompute context ceiling/trigger from `turn.context_window` on every
        // iteration so mid-turn model fallbacks enforce the active model's window.
        let ceiling = if turn.context_window == 0 {
            u64::MAX
        } else {
            // The ceiling is derived from the model's real window; the old
            // hard-coded 150k cap is gone (`docs/04-agent-runtime.md`).
            tokens::ceiling(turn.context_window, state.compaction.ceiling_tokens)
        };
        let trigger = if turn.context_window == 0 {
            u64::MAX
        } else {
            tokens::trigger(ceiling, turn.context_window, state.compaction.buffer)
        };
        let observer_grant = usize::try_from(self.take_granted_steps(session)).unwrap_or(0);
        if observer_grant > 0 && state.cap >= state.policy.min_cap {
            let headroom =
                budget::remaining_ceiling_with_policy(&state.grants, turn.max_steps, &state.policy);
            let granted = observer_grant.min(headroom);
            if granted > 0 {
                state.cap = state.cap.saturating_add(granted);
                state.grants.push(granted);
                tracing::info!(
                    session = %session,
                    granted,
                    cap = state.cap,
                    reason = "observer grant",
                    "step budget extended by observer"
                );
                self.emit(
                    session,
                    &turn.directory,
                    SessionExecutionStepExtended {
                        session_id: session.to_owned(),
                        steps: granted,
                        total_steps: state.cap,
                        grant_index: state.grants.len(),
                        reason: "observer grant",
                    },
                )
                .await?;
            }
        }
        // Publish the step this iteration is about to run. Placing it at
        // the loop top covers all three `step_number += 1` sites below
        // (length continuation, verification nudge, normal advance) with a
        // single write instead of three.
        self.set_step(
            session,
            u32::try_from(state.step_number).unwrap_or(u32::MAX),
        );
        let published_cap = u32::try_from(state.cap).unwrap_or(u32::MAX);
        self.set_step_budget(session, published_cap);
        let headroom = if state.cap >= state.policy.min_cap {
            budget::remaining_ceiling_with_policy(&state.grants, turn.max_steps, &state.policy)
        } else {
            0
        };
        self.set_budget_headroom(session, u32::try_from(headroom).unwrap_or(u32::MAX));
        if cancel.is_cancelled() {
            return Ok(StepControl::Finished(ExecutionOutcome::Interrupted(
                cancel.reason(),
            )));
        }
        // Steered `compaction` rows run ahead of steered prompts at step
        // boundaries so steered messages remain verbatim after the summary;
        // `queue` compactions (e.g. `compact_context`) wait for turn end.
        // Also run after a step-0 overflow compaction `Restart`
        // (`state.auto_compactions > 0`).
        if state.step_number > 0 || state.auto_compactions > 0 {
            let ran_compaction = match self
                .run_boundary_steered_compactions(
                    session,
                    turn,
                    &mut state.context,
                    &mut state.compacted_at_estimate,
                    cancel,
                )
                .await
            {
                Ok(ran) => ran,
                Err(RuntimeError::Cancelled) => {
                    return Ok(StepControl::Finished(ExecutionOutcome::Interrupted(
                        cancel.reason(),
                    )));
                }
                Err(error) => return Err(error),
            };
            if self.promote_steers(session, &turn.directory).await? || ran_compaction {
                if ran_compaction {
                    state.stall_guard.clear_reads();
                }
                state.context = self.load_context(session).await?;
                self.refresh_turn_instructions(session, turn).await?;
            }
        }
        let mut step_estimate: Option<u64> = None;
        if state.auto_compactions < MAX_AUTO_COMPACTIONS_PER_TURN && state.guard_armed {
            let estimate = self
                .estimate_turn_tokens(session, turn, &state.context)
                .await?;
            step_estimate = Some(estimate);
            let grew_since_compaction = state
                .compacted_at_estimate
                .is_none_or(|previous| estimate > previous);
            if estimate > trigger && grew_since_compaction {
                // `guard` names the ceiling path even when `compaction.auto`
                // armed it: the trigger explains the decision, and the wire
                // `reason` stays `auto` for compatibility.
                tracing::info!(
                    session = %session,
                    estimate,
                    trigger,
                    ceiling,
                    "threshold compaction"
                );
                let request = compaction::CompactionRequest::new(CompactionTrigger::Guard)
                    .with_pressure(estimate, trigger, (ceiling != u64::MAX).then_some(ceiling));
                match self
                    .compact(session, turn, &state.context, cancel, request)
                    .await
                {
                    Ok(()) => {
                        state.stall_guard.clear_reads();
                        state.context = self.load_context(session).await?;
                        self.refresh_turn_instructions(session, turn).await?;
                        let post_estimate = self
                            .estimate_turn_tokens(session, turn, &state.context)
                            .await?;
                        step_estimate = Some(post_estimate);
                        state.auto_compactions += 1;
                        state.compacted_at_estimate = Some(post_estimate);
                    }
                    Err(RuntimeError::Cancelled) => {
                        return Ok(StepControl::Finished(ExecutionOutcome::Interrupted(
                            cancel.reason(),
                        )));
                    }
                    Err(error) => {
                        tracing::warn!(
                            session = %session,
                            %error,
                            "auto-compaction failed; continuing turn without wedging"
                        );
                        state.compacted_at_estimate = Some(estimate);
                    }
                }
            }
        }

        let context_pressure_notice = if turn.context_window > 0
            && state.context.len() >= 6
            && turn.tool_names.iter().any(|name| name == "compact_context")
        {
            let estimate = match step_estimate {
                Some(estimate) => estimate,
                None => {
                    self.estimate_turn_tokens(session, turn, &state.context)
                        .await?
                }
            };
            let effective_trigger = trigger.min(ceiling.min(turn.context_window * 85 / 100));
            let pct = ((estimate.saturating_mul(100)) / turn.context_window).min(100);
            if effective_trigger > 0
                && estimate.saturating_mul(100) >= effective_trigger.saturating_mul(65)
            {
                Some(format!(
                    "<system-reminder>\n[meter] step={}/{} context={estimate}/{} ({pct}%) trigger={effective_trigger}\n\
                     Context budget: ~{pct}% used (~{estimate}/{} tokens; compaction trigger {effective_trigger}). \
                     Call `compact_context` with a focused handoff `note` before starting a \
                     major new phase so compaction compresses cleanly at the turn \
                     boundary.\n</system-reminder>",
                    state.step_number + 1,
                    state.cap,
                    turn.context_window,
                    turn.context_window,
                ))
            } else if pct >= 35 {
                Some(format!(
                    "<system-reminder>\n[meter] step={}/{} context={estimate}/{} ({pct}%) trigger={effective_trigger}\n</system-reminder>",
                    state.step_number + 1,
                    state.cap,
                    turn.context_window,
                ))
            } else {
                None
            }
        } else {
            None
        };
        Ok(StepControl::Next(context_pressure_notice))
    }
}
