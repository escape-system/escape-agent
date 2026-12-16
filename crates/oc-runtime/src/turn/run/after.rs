use std::sync::Arc;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::assistant::assistant_text;
use super::super::budget;
use super::super::stats::TurnStats;
use super::super::stats::collect_tool_lines;
use super::super::types::{ExecutionOutcome, ResolvedTurn};
use super::super::{repetition, verify};
use super::state::RunState;
use super::stream_call::StreamedStep;
use super::{can_run_tool_step_next, is_coordinated_worker, is_instruction_mutating_tool};

impl Runtime {
    /// Applies the one-step post-stream pipeline: tool execution, step
    /// settlement, stall tracking, output-limit continuation, verification
    /// nudges, and the terminal step-budget decision.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) async fn run_after_step(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        cancel: &Arc<CancelToken>,
        turn_stats: &mut TurnStats,
        state: &mut RunState,
        streamed: StreamedStep,
    ) -> Result<Option<ExecutionOutcome>, RuntimeError> {
        let StreamedStep {
            mut step,
            reservation,
            final_call,
        } = streamed;
        let mut step_reservation = reservation;
        state.pending_output_continuation = false;

        if !final_call && !step.calls.is_empty() {
            state.length_continuations = 0;
            turn_stats.tool_calls = turn_stats.tool_calls.saturating_add(step.calls.len());
            for call in &step.calls {
                if let Some(warning) = state.stall_guard.record_and_check(&call.name, &call.input) {
                    state.pending_stall_notice.get_or_insert(warning);
                }
            }
            match self
                .execute_tools(
                    session,
                    turn,
                    &mut step.state,
                    &step.calls,
                    step.eager.take(),
                    cancel,
                )
                .await
            {
                Ok(()) => {
                    if step
                        .calls
                        .iter()
                        .any(|call| is_instruction_mutating_tool(&call.name))
                    {
                        self.refresh_turn_instructions(session, turn).await?;
                    }
                }
                Err(RuntimeError::Cancelled) => {
                    if let (Some(budget), Some(res)) =
                        (state.cost_budget.as_mut(), step_reservation.take())
                    {
                        let actual_uc =
                            oc_subagents::usd_to_uc(oc_types::serde_helpers::finite_f64(
                                step.state.cost.unwrap_or(step.cost),
                            ));
                        let _ = budget.settle(res, actual_uc);
                    }
                    return Ok(Some(ExecutionOutcome::Interrupted(cancel.reason())));
                }
                Err(error) => {
                    if let (Some(budget), Some(res)) =
                        (state.cost_budget.as_mut(), step_reservation.take())
                    {
                        let actual_uc =
                            oc_subagents::usd_to_uc(oc_types::serde_helpers::finite_f64(
                                step.state.cost.unwrap_or(step.cost),
                            ));
                        let _ = budget.settle(res, actual_uc);
                    }
                    return Err(error);
                }
            }
        }
        self.finish_step(session, turn, &mut step).await?;
        if let (Some(budget), Some(reservation)) =
            (state.cost_budget.as_mut(), step_reservation.take())
        {
            let actual_uc = oc_subagents::usd_to_uc(step.state.cost.unwrap_or(step.cost));
            if let Err(err) = budget.settle(reservation, actual_uc) {
                tracing::warn!(session = %session, %err, "session affine cost budget exhausted");
                return Ok(Some(ExecutionOutcome::Failed(
                    oc_types::message::StructuredError::new("BudgetError", err.to_string()),
                )));
            }
        }
        for part in &step.state.content {
            if let oc_types::message::AssistantPart::Tool(tool) = part {
                match &tool.state {
                    oc_types::message::ToolState::Error { input, error, .. } => {
                        if let Some(warning) =
                            state
                                .stall_guard
                                .record_failure(&tool.name, input, &error.message)
                        {
                            state.pending_stall_notice.get_or_insert(warning);
                        }
                    }
                    oc_types::message::ToolState::Completed { input, .. } => {
                        state.stall_guard.record_mutation(&tool.name, input);
                    }
                    _ => {}
                }
            }
        }
        collect_tool_lines(turn_stats, &step.state, state.step_number);
        budget::observe(&mut state.observations, &step.state.content);
        if !final_call
            && step.calls.is_empty()
            && step.state.finish == Some(oc_types::message::FinishReason::Length)
            && state.length_continuations < 2
        {
            let text = assistant_text(&step.state);
            if repetition::is_repetition_dominated(&text) {
                tracing::warn!(
                    session = %session,
                    "suppressed length continuation because response is repetition-dominated"
                );
            } else {
                state.length_continuations += 1;
                state.pending_output_continuation = true;
                state.step_number += 1;
                state.context = self.load_context(session).await?;
                return Ok(None);
            }
        }
        if !final_call
            && step.calls.is_empty()
            && verify::verify_on_stop_enabled(&self.inner.config.config)
            && !is_coordinated_worker(&turn.info)
            && can_run_tool_step_next(
                state.step_number,
                state.cap,
                &state.grants,
                turn.max_steps,
                &state.policy,
            )
        {
            let needs_local_verification = !turn_stats.changed_code_files.is_empty()
                && match (
                    turn_stats.last_verification_step,
                    turn_stats.last_code_mutation_step,
                ) {
                    (Some(v), Some(m)) => v < m,
                    (None, Some(_)) => true,
                    _ => false,
                };
            let tree_unverified = if !needs_local_verification
                && turn.info.parent_id.is_none()
                && !self.has_active_tree_delegates(session).await
            {
                self.tree_unverified_items_for_session(session).await
            } else {
                Vec::new()
            };
            if (needs_local_verification || !tree_unverified.is_empty())
                && turn_stats.verify_nudges < 2
            {
                turn_stats.verify_nudges += 1;
                let verify_files: Vec<String> = if turn_stats.changed_code_files.is_empty() {
                    tree_unverified
                } else {
                    turn_stats.changed_code_files.clone()
                };
                let radar = oc_tools::code_map::collect_post_edit_radar(
                    std::path::Path::new(&turn.directory),
                    &verify_files,
                    true,
                )
                .await;
                state.pending_verify_nudge = Some(verify::build_verification_nudge_with_radar(
                    &verify_files,
                    Some(&radar),
                ));
                state.step_number += 1;
                state.context = self.load_context(session).await?;
                return Ok(None);
            }
        }
        if final_call || step.calls.is_empty() {
            self.note_step_progress_clear_retry(session);
            if final_call && state.step_number > 0 {
                // Any eligible automatic or observer extension already ran at the
                // top of this step before `final_call` disabled tools; reaching
                // here means the hard ceiling was genuinely exhausted.
                return Ok(Some(ExecutionOutcome::StepLimited {
                    steps: u64::try_from(state.cap).unwrap_or(u64::MAX),
                }));
            }
            return Ok(Some(ExecutionOutcome::Succeeded));
        }
        self.note_step_progress_clear_retry(session);
        state.step_number += 1;
        state.context = self.load_context(session).await?;
        Ok(None)
    }
}
