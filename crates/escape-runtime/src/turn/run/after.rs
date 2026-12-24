use std::sync::Arc;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::assistant::assistant_text;
use super::super::budget;
use super::super::stats::TurnStats;
use super::super::types::{ExecutionOutcome, ResolvedTurn};
use super::super::{repetition, verify};
use super::state::{PendingContinuation, RunState};
use super::stream_call::StreamedStep;
use super::{can_run_tool_step_next, is_coordinated_worker, is_instruction_mutating_tool};

const MAX_EMPTY_RESPONSE_CONTINUATIONS: usize = 2;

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
        state.pending_continuation = PendingContinuation::None;
        state.pending_stop_hook = None;

        if !final_call && !step.calls.is_empty() {
            state.length_continuations = 0;
            state.empty_response_continuations = 0;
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
                            escape_subagents::usd_to_uc(escape_types::serde_helpers::finite_f64(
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
                            escape_subagents::usd_to_uc(escape_types::serde_helpers::finite_f64(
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
            let actual_uc = escape_subagents::usd_to_uc(step.state.cost.unwrap_or(step.cost));
            if let Err(err) = budget.settle(reservation, actual_uc) {
                tracing::warn!(session = %session, %err, "session affine cost budget exhausted");
                return Ok(Some(ExecutionOutcome::Failed(
                    escape_types::message::StructuredError::new("BudgetError", err.to_string()),
                )));
            }
        }
        let mut step_had_successful_tool = false;
        for part in &step.state.content {
            if let escape_types::message::AssistantPart::Tool(tool) = part {
                match &tool.state {
                    escape_types::message::ToolState::Error { input, error, .. } => {
                        if let Some(warning) =
                            state
                                .stall_guard
                                .record_failure(&tool.name, input, &error.message)
                        {
                            state.pending_stall_notice.get_or_insert(warning);
                        }
                    }
                    escape_types::message::ToolState::Completed { input, .. } => {
                        step_had_successful_tool = true;
                        state.stall_guard.record_mutation(&tool.name, input);
                    }
                    _ => {}
                }
            }
        }
        let visible_text = assistant_text(&step.state);
        if !visible_text.is_empty() {
            state.empty_response_continuations = 0;
        }
        budget::observe(&mut state.observations, &step.state.content);
        if !final_call
            && step.calls.is_empty()
            && step.state.finish == Some(escape_types::message::FinishReason::Length)
            && state.length_continuations < 2
        {
            if repetition::is_repetition_dominated(&visible_text) {
                tracing::warn!(
                    session = %session,
                    "suppressed length continuation because response is repetition-dominated"
                );
            } else {
                state.length_continuations += 1;
                state.pending_continuation = PendingContinuation::OutputLimit;
                state.last_step_had_successful_tool = false;
                state.step_number += 1;
                state.context = self.load_context(session).await?;
                return Ok(None);
            }
        }
        if !final_call
            && step.calls.is_empty()
            && step.state.finish == Some(escape_types::message::FinishReason::Stop)
            && !state.last_step_had_successful_tool
            && visible_text.is_empty()
            && state.empty_response_continuations < MAX_EMPTY_RESPONSE_CONTINUATIONS
            && state.step_number.saturating_add(1) < state.cap
        {
            state.empty_response_continuations += 1;
            state.pending_continuation = PendingContinuation::EmptyResponse;
            state.last_step_had_successful_tool = false;
            state.step_number += 1;
            state.context = self.load_context(session).await?;
            tracing::debug!(
                session = %session,
                attempt = state.empty_response_continuations,
                "continuing empty or thinking-only stop with bounded hidden nudge"
            );
            return Ok(None);
        }
        if !final_call
            && step.calls.is_empty()
            && verify::verify_on_stop_enabled(&self.inner.config.config)
            && !is_coordinated_worker(&turn.info)
            && !self.has_active_tree_delegates(session).await
            && can_run_tool_step_next(
                state.step_number,
                state.cap,
                &state.grants,
                turn.max_steps,
                &state.policy,
            )
        {
            let unverified = self.derived_unverified_states_for_stop(session).await;
            for blocker in unverified {
                if self
                    .has_pending_verification(&blocker.repo_root, &blocker.snapshot_hash)
                    .await
                {
                    continue;
                }
                match self
                    .auto_enqueue_verification(
                        session,
                        std::path::Path::new(&blocker.repo_root),
                        &blocker.snapshot_hash,
                    )
                    .await
                {
                    Ok(queued) if !queued.is_empty() => continue,
                    Ok(_) => {}
                    Err(error) => {
                        tracing::warn!(
                            session = %session,
                            repo = %blocker.repo_root,
                            %error,
                            "failed to auto-enqueue async verification recipe"
                        );
                    }
                }
                let count = self
                    .inner
                    .config
                    .store
                    .nudge_count(
                        session,
                        &blocker.repo_root,
                        &blocker.snapshot_hash,
                        &blocker.blocker_key,
                    )
                    .await
                    .unwrap_or(0);
                if count >= 2 {
                    continue;
                }
                let verify_files = if blocker.unverified_files.is_empty() {
                    blocker.files.clone()
                } else {
                    blocker.unverified_files.clone()
                };
                let radar = escape_tools::code_map::collect_post_edit_radar(
                    std::path::Path::new(&blocker.repo_root),
                    &verify_files,
                    true,
                )
                .await;
                let Some(_) =
                    verify::record_verification_nudge(self, session, &turn.directory, &blocker)
                        .await
                else {
                    continue;
                };
                state.pending_verify_nudge = Some(verify::build_repo_verification_nudge_for_owner(
                    &blocker.repo_root,
                    &verify_files,
                    &blocker.failed_verifications,
                    &blocker.degraded_verifications,
                    Some(&radar),
                    blocker.edited_by_self,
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
            if !final_call && let Some(hooks) = self.plugin_hooks() {
                if state.stop_hook_blocks < crate::runtime::MAX_STOP_HOOK_BLOCKS {
                    match hooks
                        .on_idle(
                            session.to_owned(),
                            turn.directory.clone(),
                            state.stop_hook_blocks,
                        )
                        .await
                    {
                        crate::runtime::StopHookDecision::Allow => {}
                        crate::runtime::StopHookDecision::Continue { reason } => {
                            if state.step_number.saturating_add(1) < state.cap {
                                state.stop_hook_blocks = state.stop_hook_blocks.saturating_add(1);
                                state.pending_stop_hook = Some(reason);
                                state.last_step_had_successful_tool = false;
                                state.step_number += 1;
                                state.context = self.load_context(session).await?;
                                return Ok(None);
                            }
                            tracing::warn!(
                                session = %session,
                                step = state.step_number,
                                cap = state.cap,
                                stop_hook_blocks = state.stop_hook_blocks,
                                "stop hook requested continuation at step cap; settling cleanly"
                            );
                        }
                    }
                } else {
                    tracing::warn!(
                        session = %session,
                        stop_hook_blocks = state.stop_hook_blocks,
                        max_stop_hook_blocks = crate::runtime::MAX_STOP_HOOK_BLOCKS,
                        "stop hook block cap reached; settling cleanly"
                    );
                }
            }
            return Ok(Some(ExecutionOutcome::Succeeded));
        }
        self.note_step_progress_clear_retry(session);
        state.last_step_had_successful_tool = step_had_successful_tool;
        state.step_number += 1;
        state.context = self.load_context(session).await?;
        Ok(None)
    }
}
