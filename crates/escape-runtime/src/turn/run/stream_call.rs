use std::sync::Arc;

use escape_types::payload::CompactionTrigger;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::compaction;
use super::super::types::{ExecutionOutcome, ResolvedTurn, StepRun};
use super::MAX_AUTO_COMPACTIONS_PER_TURN;
use super::request::StepRequest;
use super::state::{RunState, StepControl};

pub(super) struct StreamedStep {
    pub(super) step: StepRun,
    pub(super) reservation: Option<escape_subagents::BudgetReservation>,
    pub(super) final_call: bool,
}

impl Runtime {
    /// Reserves cost budget, streams one model step, and handles provider
    /// overflow by compacting and restarting the loop. Terminal and restart
    /// cases are returned as [`StepControl`] instead of returning from
    /// `run_steps` directly.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) async fn run_stream_step(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        cancel: &Arc<CancelToken>,
        state: &mut RunState,
        request: StepRequest,
    ) -> Result<StepControl<StreamedStep>, RuntimeError> {
        let StepRequest {
            final_call,
            messages,
            envelope,
        } = request;
        let mut step_reservation = if let Some(budget) = state.cost_budget.as_mut() {
            if budget.remaining_uc() == 0 {
                return Ok(StepControl::Finished(ExecutionOutcome::Failed(
                    escape_types::message::StructuredError::new(
                        "BudgetError",
                        "Session USD cost budget exhausted.",
                    ),
                )));
            }
            let reserve_uc = budget.remaining_uc().min(1_000);
            Some(budget.reserve(reserve_uc).map_err(|err| {
                RuntimeError::Config(format!("affine budget reservation failed: {err}"))
            })?)
        } else {
            None
        };
        let step = match self
            .stream_step(session, turn, messages, final_call, cancel, envelope)
            .await
        {
            Ok(step) => step,
            Err(RuntimeError::Cancelled) => {
                refund_reservation(&mut state.cost_budget, &mut step_reservation);
                return Ok(StepControl::Finished(ExecutionOutcome::Interrupted(
                    cancel.reason(),
                )));
            }
            Err(error)
                if state.auto_compactions < MAX_AUTO_COMPACTIONS_PER_TURN
                    && compaction::is_context_overflow_message(&error.to_string()) =>
            {
                refund_reservation(&mut state.cost_budget, &mut step_reservation);
                // A provider overflow is the same automatic budget as the
                // threshold guard: one turn can compact at most
                // `MAX_AUTO_COMPACTIONS_PER_TURN` times in total, so a loop
                // of overflows cannot bypass the documented cap.
                let request = compaction::CompactionRequest::new(CompactionTrigger::Overflow);
                match self
                    .compact(session, turn, &state.context, cancel, request)
                    .await
                {
                    Ok(()) => {
                        state.stall_guard.clear_reads();
                        state.auto_compactions += 1;
                        state.context = self.load_context(session).await?;
                        self.refresh_turn_instructions(session, turn).await?;
                        state.compacted_at_estimate = self
                            .estimate_turn_tokens(session, turn, &state.context)
                            .await
                            .ok();
                        return Ok(StepControl::Restart);
                    }
                    Err(RuntimeError::Cancelled) => {
                        return Ok(StepControl::Finished(ExecutionOutcome::Interrupted(
                            cancel.reason(),
                        )));
                    }
                    Err(compact_err) => {
                        return Ok(StepControl::Finished(ExecutionOutcome::Failed(
                            compact_err.structured(),
                        )));
                    }
                }
            }
            Err(error) => {
                refund_reservation(&mut state.cost_budget, &mut step_reservation);
                return Ok(StepControl::Finished(ExecutionOutcome::Failed(
                    error.structured(),
                )));
            }
        };
        Ok(StepControl::Next(StreamedStep {
            step,
            reservation: step_reservation,
            final_call,
        }))
    }
}

fn refund_reservation(
    cost_budget: &mut Option<escape_subagents::CostBudget>,
    reservation: &mut Option<escape_subagents::BudgetReservation>,
) {
    if let (Some(budget), Some(res)) = (cost_budget.as_mut(), reservation.take()) {
        let _ = budget.settle(res, 0);
    }
}
