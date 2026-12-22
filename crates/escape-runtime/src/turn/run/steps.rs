use std::sync::Arc;

use serde_json::Value;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::budget;
use super::super::stall;
use super::super::stats::TurnStats;
use super::super::step_grants;
use super::super::types::{ExecutionOutcome, ResolvedTurn};
use super::state::{PendingContinuation, RunState, StepControl};

impl Runtime {
    #[allow(clippy::too_many_lines)]
    pub(in crate::turn) async fn run_steps(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        cancel: &Arc<CancelToken>,
        turn_stats: &mut TurnStats,
    ) -> Result<ExecutionOutcome, RuntimeError> {
        let context = self.load_context(session).await?;
        // Re-trigger key of the last automatic compaction: the token estimate
        // observed immediately after it finished. A compaction that fails to
        // shrink the prompt must not run again for the same pressure, so the
        // guard fires only when the estimate grows past that post state. A
        // context-length key could not express that: a swap of equal-length
        // messages re-armed it, and a genuinely larger prompt could match an
        // older length.
        let compacted_at_estimate: Option<u64> = None;
        let auto_compactions = 0_usize;
        let length_continuations = 0_usize;
        let empty_response_continuations = 0_usize;
        let stop_hook_blocks = 0_u32;
        let pending_continuation = PendingContinuation::None;
        let pending_stop_hook: Option<String> = None;
        let last_step_had_successful_tool = false;
        let pending_verify_nudge: Option<String> = None;
        let pending_stall_notice: Option<String> = None;
        let stall_guard = stall::StallGuard::default();
        let step_number = 0_usize;
        // Publish the live step for `observer_pass` (`RootContext.step`). Every
        // `step_number += 1` below re-publishes at the top of the next
        // iteration, so the counter always names the request in flight.
        self.set_step(session, 0);
        // The live step budget. It starts at the configured `agent.steps` plus
        // every grant the durable log already records for this session's open
        // execution window ([`super::super::step_grants::replay`]), so the effective cap
        // is a function of committed state rather than process memory: a restart
        // rebuilds it from the `session.execution.step_extended` rows instead of
        // silently resetting to `turn.max_steps`. `turn.max_steps` remains the
        // initial cap the ceiling and the `StepLimited` count are expressed in.
        let policy = budget::BudgetPolicy::from_merged(&self.inner.config.config.merged());
        let replayed = step_grants::replay(self, session, turn.max_steps, &policy).await?;
        if replayed.dropped > 0 {
            tracing::warn!(
                session = %session,
                dropped = replayed.dropped,
                cap = replayed.cap,
                "recorded step grants exceed the current step_budget policy; not inherited"
            );
        }
        let cap = replayed.cap;
        if !replayed.mission_steps.is_empty() {
            tracing::info!(
                session = %session,
                mission_grants = replayed.mission_steps.len(),
                cap,
                "inherited mission-budget step grants from the durable log"
            );
        }
        // Grants already committed to the log count against `max_extensions` and
        // the ceiling, so a resumed turn cannot grant a second time for an
        // extension the previous process already recorded.
        let grants: Vec<usize> = replayed.steps;
        // Tool evidence for the whole turn, in execution order. It is
        // accumulated from the steps that actually ran tools because the
        // limit-reaching request is sent with tools disabled and the streamer
        // skips every tool event on a `final_call` (`stream.rs`), so
        // `step.state.content` at the limit branch only ever holds text.
        let observations: Vec<budget::ToolObservation> = Vec::new();
        let compaction = self.compaction_config();
        let guard_armed = compaction.auto || compaction.ceiling_tokens.is_some();
        let merged_cfg = self.inner.config.config.merged();
        let cost_budget = turn
            .info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("costBudgetUsd"))
            .or_else(|| merged_cfg.pointer("/models/cost_budget_usd"))
            .and_then(Value::as_f64)
            .filter(|usd| usd.is_finite() && *usd > 0.0)
            .map(|usd| {
                let total_uc = escape_subagents::usd_to_uc(usd);
                let prior_cost = if turn.info.cost.is_finite() && turn.info.cost > 0.0 {
                    turn.info.cost
                } else {
                    0.0
                };
                escape_subagents::CostBudget::new(
                    total_uc.saturating_sub(escape_subagents::usd_to_uc(prior_cost)),
                )
            });
        let mut state = RunState {
            context,
            compacted_at_estimate,
            auto_compactions,
            length_continuations,
            empty_response_continuations,
            stop_hook_blocks,
            pending_continuation,
            pending_stop_hook,
            last_step_had_successful_tool,
            pending_verify_nudge,
            pending_stall_notice,
            stall_guard,
            step_number,
            cap,
            grants,
            observations,
            compaction,
            guard_armed,
            cost_budget,
            policy,
        };

        loop {
            self.note_progress_from(session, None, "step");
            let context_pressure_notice = match self
                .run_iteration_setup(session, turn, cancel, &mut state)
                .await?
            {
                StepControl::Next(notice) => notice,
                StepControl::Restart => continue,
                StepControl::Finished(outcome) => return Ok(outcome),
            };
            let request = self
                .run_build_step_request(
                    session,
                    turn,
                    &mut state,
                    turn_stats,
                    context_pressure_notice,
                )
                .await?;
            let streamed = match self
                .run_stream_step(session, turn, cancel, &mut state, request)
                .await?
            {
                StepControl::Next(streamed) => streamed,
                StepControl::Restart => continue,
                StepControl::Finished(outcome) => return Ok(outcome),
            };
            if let Some(outcome) = self
                .run_after_step(session, turn, cancel, turn_stats, &mut state, streamed)
                .await?
            {
                return Ok(outcome);
            }
        }
    }
}
