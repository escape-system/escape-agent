use escape_llm::LlmMessage;
use escape_types::payload::RequestInjection;

use crate::prompt::{self, MAX_STEPS_PROMPT};
use crate::runtime::{Runtime, RuntimeError};

use super::super::SessionExecutionStepExtended;
use super::super::budget;
use super::super::request_envelope::{self, RequestEnvelopeSeed};
use super::super::stats::TurnStats;
use super::super::step_grants;
use super::super::types::ResolvedTurn;
use super::state::{PendingContinuation, RunState};

pub(super) struct StepRequest {
    pub(super) final_call: bool,
    pub(super) messages: Vec<LlmMessage>,
    pub(super) envelope: RequestEnvelopeSeed,
}

impl Runtime {
    /// Extends the step budget at the cap and composes the model request for
    /// one step: derived context messages plus the volatile splices recorded
    /// in the request envelope.
    #[allow(clippy::too_many_lines, clippy::too_many_arguments)]
    pub(super) async fn run_build_step_request(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        state: &mut RunState,
        turn_stats: &TurnStats,
        context_pressure_notice: Option<String>,
    ) -> Result<StepRequest, RuntimeError> {
        // Evaluate automatic step-budget extension *before* treating this
        // step as `final_call` so an eligible extension continues seamlessly
        // with tools enabled instead of first forcing a tool-less summary.
        if state.step_number >= state.cap
            && state.step_number > 0
            && state.cap >= state.policy.min_cap
        {
            let decision = budget::evaluate_with_policy(
                &state.observations,
                turn_stats.tool_calls,
                &state.grants,
                turn.max_steps,
                &state.policy,
            );
            if let Some(granted) = decision.grant.filter(|granted| *granted > 0) {
                state.cap = state.cap.saturating_add(granted);
                state.grants.push(granted);
                let published_cap = u32::try_from(state.cap).unwrap_or(u32::MAX);
                self.set_step_budget(session, published_cap);
                tracing::info!(
                    session = %session,
                    granted,
                    cap = state.cap,
                    reason = decision.reason,
                    "step budget extended"
                );
                self.emit(
                    session,
                    &turn.directory,
                    SessionExecutionStepExtended {
                        session_id: session.to_owned(),
                        steps: granted,
                        total_steps: state.cap,
                        grant_index: state.grants.len(),
                        reason: decision.reason,
                    },
                )
                .await?;
            } else if let Some(context) = self.mission_extension_context(session).await? {
                let mission_decision = budget::evaluate_mission_extension(
                    &state.observations,
                    turn_stats.tool_calls,
                    context.recorded_mission_grants,
                    state.cap,
                    &state.policy,
                    context.limits,
                );
                if let Some(granted) = mission_decision.grant.filter(|granted| *granted > 0) {
                    state.cap = state.cap.saturating_add(granted);
                    let published_cap = u32::try_from(state.cap).unwrap_or(u32::MAX);
                    self.set_step_budget(session, published_cap);
                    let grant_index = state
                        .grants
                        .len()
                        .saturating_add(context.recorded_mission_grants)
                        .saturating_add(1);
                    tracing::info!(
                        session = %session,
                        mission = %context.mission_id,
                        granted,
                        cap = state.cap,
                        reason = mission_decision.reason,
                        "mission step budget extended"
                    );
                    self.emit(
                        session,
                        &turn.directory,
                        budget::SessionExecutionMissionStepExtended {
                            session_id: session.to_owned(),
                            mission_id: context.mission_id,
                            steps: granted,
                            total_steps: state.cap,
                            grant_index,
                            reason: mission_decision.reason,
                        },
                    )
                    .await?;
                }
            }
        }

        let step_number = state.step_number;
        let cap = state.cap;
        let final_call = step_number >= cap;
        // `state.context` is the request's pure function of the durable rows;
        // every splice below is model-visible but not recomputable, so each one
        // is recorded in `injections` and published with the request envelope.
        let mut injected: Vec<RequestInjection> = Vec::new();
        let mut messages = state.context.clone();
        if let Some(supplement) = &turn.epoch_supplement {
            messages.push(LlmMessage::user(supplement.clone()));
            injected.push(RequestInjection::new(
                request_envelope::KIND_EPOCH_SUPPLEMENT,
                supplement.clone(),
            ));
        }
        match state.pending_continuation {
            PendingContinuation::None => {}
            PendingContinuation::OutputLimit => {
                messages.push(LlmMessage::user(prompt::CONTINUE_AFTER_OUTPUT_LIMIT_PROMPT));
                injected.push(RequestInjection::new(
                    request_envelope::KIND_OUTPUT_CONTINUATION,
                    prompt::CONTINUE_AFTER_OUTPUT_LIMIT_PROMPT,
                ));
            }
            PendingContinuation::EmptyResponse => {
                messages.push(LlmMessage::user(prompt::EMPTY_RESPONSE_CONTINUATION_PROMPT));
                injected.push(RequestInjection::new(
                    request_envelope::KIND_EMPTY_RESPONSE_CONTINUATION,
                    prompt::EMPTY_RESPONSE_CONTINUATION_PROMPT,
                ));
            }
        }
        if let Some(reason) = state.pending_stop_hook.take() {
            let prompt_text = format!(
                "[System: Stop hook requested continuation before settling:\n{reason}\n\
                 Continue working or resolve the issue before finishing.]"
            );
            messages.push(LlmMessage::user(prompt_text.clone()));
            injected.push(RequestInjection::new(
                request_envelope::KIND_STOP_HOOK_CONTINUATION,
                prompt_text,
            ));
        }
        if let Some(nudge) = state.pending_verify_nudge.take() {
            messages.push(LlmMessage::user(nudge.clone()));
            injected.push(RequestInjection::new(
                request_envelope::KIND_VERIFY_NUDGE,
                nudge,
            ));
        }
        if let Some(notice) = state.pending_stall_notice.take() {
            messages.push(LlmMessage::user(notice.clone()));
            injected.push(RequestInjection::new(
                request_envelope::KIND_STALL_NOTICE,
                notice,
            ));
        }
        if let Some(notice) = context_pressure_notice {
            messages.push(LlmMessage::user(notice.clone()));
            injected.push(RequestInjection::new(
                request_envelope::KIND_CONTEXT_PRESSURE,
                notice,
            ));
        }
        if final_call {
            messages.push(LlmMessage::user(MAX_STEPS_PROMPT));
            injected.push(RequestInjection::new(
                request_envelope::KIND_MAX_STEPS,
                MAX_STEPS_PROMPT,
            ));
        } else if cap >= state.policy.min_cap {
            let remaining = cap - step_number;
            let can_auto_extend =
                budget::can_extend_with_policy(&state.grants, turn.max_steps, cap, &state.policy);
            if !can_auto_extend && remaining <= 5 {
                let warning = format!(
                    "<system-reminder>\n{remaining} tool-enabled step(s) remain before the hard \
                     step limit ({}/{}). {}\n</system-reminder>",
                    step_number + 1,
                    cap,
                    prompt::STEP_BUDGET_WARNING
                );
                messages.push(LlmMessage::user(warning.clone()));
                injected.push(RequestInjection::new(
                    request_envelope::KIND_STEP_BUDGET,
                    warning,
                ));
            } else if can_auto_extend && remaining <= 3 {
                let checkpoint = format!(
                    "<system-reminder>\nCheckpoint: {remaining} tool-enabled step(s) remain in the \
                     current slice ({}/{cap}); automatic extension applies while tool progress \
                     continues. Keep investigating systematically.\n</system-reminder>",
                    step_number + 1,
                );
                messages.push(LlmMessage::user(checkpoint.clone()));
                injected.push(RequestInjection::new(
                    request_envelope::KIND_STEP_BUDGET,
                    checkpoint,
                ));
            }
        }
        let envelope = RequestEnvelopeSeed::new(
            u32::try_from(step_number).unwrap_or(u32::MAX),
            &state.context,
            injected,
        );
        Ok(StepRequest {
            final_call,
            messages,
            envelope,
        })
    }

    /// Loads the active mission's step-extension context when it still has at
    /// least one non-terminal plan node. Returns `None` when no mission exists,
    /// the plan is empty/finished, or the query fails closed.
    async fn mission_extension_context(
        &self,
        session: &str,
    ) -> Result<Option<budget::MissionExtensionContext>, RuntimeError> {
        let Some(mission) = self.active_mission(session).await? else {
            return Ok(None);
        };
        let nodes = self.list_plan_nodes(&mission.id).await?;
        if !nodes
            .iter()
            .any(|node| budget::plan_node_is_open(&node.status))
        {
            return Ok(None);
        }
        let recorded_mission_grants =
            step_grants::mission_grants_recorded(self, session, &mission.id).await?;
        Ok(Some(budget::MissionExtensionContext {
            mission_id: mission.id,
            limits: budget::MissionBudgetLimits::from_budget(&mission.budget),
            recorded_mission_grants,
        }))
    }
}
