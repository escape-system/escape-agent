//! Turn driver for external harness turns: spawns the harness hook and
//! projects its streamed events into the durable assistant step.

use std::sync::Arc;
use std::time::Duration;

use escape_store::{NewMessage, SessionPatch};
use escape_types::message::StructuredError;
use escape_types::payload::{SessionStepEnded, SessionStepStarted, SessionUsageUpdated};
use escape_types::{CacheTokens, MessageId, SessionInfo, Tokens};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::runtime::{
    CancelToken, HarnessTurnHook, HarnessTurnOutcome, HarnessTurnRequest, Runtime, RuntimeError,
};

use super::super::assistant::AssistantState;
use super::super::types::{ExecutionOutcome, ResolvedTurn};
use super::policy::{acp_policy_signature, build_acp_system_append};
use super::prompt::extract_harness_prompt;

struct ActiveHarnessGuard {
    runtime: Runtime,
    session_id: String,
}

impl Drop for ActiveHarnessGuard {
    fn drop(&mut self) {
        self.runtime.clear_question_waits(&self.session_id);
        self.runtime
            .inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .remove(&self.session_id);
    }
}

const CANCEL_WAIT: Duration = Duration::from_secs(3);

impl Runtime {
    /// Delegates one full conversational turn to `hook`, projecting its
    /// streamed reasoning, text, tool calls, usage, and session binding into
    /// durable transcript rows and SSE events.
    #[allow(clippy::too_many_lines)]
    pub(in crate::turn) async fn run_harness_turn(
        &self,
        session: &str,
        info: &SessionInfo,
        turn: &ResolvedTurn,
        hook: Arc<dyn HarnessTurnHook>,
        cancel: &Arc<CancelToken>,
    ) -> Result<ExecutionOutcome, RuntimeError> {
        let messages = self.list_all_messages(session).await?;
        let (prompt_text, attachments, transcript_summary) = extract_harness_prompt(&messages);
        let policy = self
            .resolve_session_policy_context(
                session,
                info,
                &turn.agent_id,
                &turn.session_rules,
                None,
            )
            .await?;
        let include_key_health =
            policy.root_restricted || policy.is_coordinator() || turn.agent_id == "organizer";
        let key_health = if include_key_health {
            crate::key_health::key_health_block(self).await
        } else {
            None
        };
        let system_append = build_acp_system_append(turn, info, &policy, key_health, hook.as_ref());
        let policy_signature = acp_policy_signature(turn, &policy);

        let created = escape_types::now_millis();
        let mut state = AssistantState::new(
            MessageId::new(),
            turn.agent_id.clone(),
            turn.model_ref.clone(),
            created,
        );
        self.inner
            .config
            .store
            .append_message(NewMessage {
                id: state.id.as_str().to_owned(),
                session_id: session.to_owned(),
                kind: "assistant".to_owned(),
                data: state.data(),
                time_created: created,
            })
            .await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepStarted {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                agent: turn.agent_id.clone(),
                model: turn.model_ref.clone(),
                snapshot: None,
                started: created,
            },
        )
        .await?;

        let raw_acp_session_id = info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get(escape_types::ACP_SESSION_ID_METADATA_KEY))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let stored_acp_policy_sig = info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get(escape_types::ACP_POLICY_SIGNATURE_METADATA_KEY))
            .and_then(Value::as_str)
            .map(str::to_owned);
        let existing_acp_session_id = raw_acp_session_id
            .as_ref()
            .filter(|_| stored_acp_policy_sig.as_deref() == Some(policy_signature.as_str()))
            .cloned();

        let permission_auto_allow = self.effect(&turn.agent_id, &turn.session_rules, "edit", "*")
            == escape_config::Effect::Allow
            && self.effect(&turn.agent_id, &turn.session_rules, "shell", "*")
                == escape_config::Effect::Allow;
        let orchestration_auto_allow =
            self.effect(&turn.agent_id, &turn.session_rules, "subagent", "*")
                != escape_config::Effect::Ask
                && self.effect(&turn.agent_id, &turn.session_rules, "read", "*")
                    == escape_config::Effect::Allow;

        let request = HarnessTurnRequest {
            session_id: session.to_owned(),
            assistant_message_id: state.id.as_str().to_owned(),
            directory: turn.directory.clone(),
            agent_id: turn.agent_id.clone(),
            model: turn.model_ref.clone(),
            resolved_model: turn.model.clone(),
            prompt_text,
            attachments,
            transcript_summary,
            system_append,
            acp_session_id: existing_acp_session_id.clone(),
            permissions: Arc::clone(&self.inner.config.permissions),
            permission_auto_allow,
            orchestration_auto_allow,
            flags: policy.flags,
            restricts_root_tools: policy.root_restricted,
            root_tools_mode: policy.root_tools_mode,
            policy_signature: policy_signature.clone(),
        };

        self.inner
            .active_harness_sessions
            .lock()
            .expect("active harness sessions lock")
            .insert(session.to_owned());
        let _active_harness_guard = ActiveHarnessGuard {
            runtime: self.clone(),
            session_id: session.to_owned(),
        };

        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge_cancel = CancellationToken::new();
        let run_cancel = bridge_cancel.clone();
        let mut handle = tokio::spawn(async move { hook.run_turn(request, run_cancel, tx).await });

        let mut usage_recorded = false;
        let mut cancelled_by_runtime = false;
        loop {
            tokio::select! {
                biased;
                () = cancel.cancelled(), if !cancelled_by_runtime => {
                    cancelled_by_runtime = true;
                    bridge_cancel.cancel();
                    break;
                }
                maybe_event = rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    self.apply_harness_event(
                        session,
                        turn,
                        &mut state,
                        event,
                        &mut usage_recorded,
                    ).await?;
                }
            }
        }

        if cancelled_by_runtime {
            while let Ok(event) = rx.try_recv() {
                let _ = self
                    .apply_harness_event(session, turn, &mut state, event, &mut usage_recorded)
                    .await;
            }
            let abort_handle = handle.abort_handle();
            if tokio::time::timeout(CANCEL_WAIT, &mut handle)
                .await
                .is_err()
            {
                abort_handle.abort();
            }
            self.close_reasoning(session, turn, &mut state).await?;
            self.close_text(session, turn, &mut state).await?;
            self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                .await;
            return Ok(ExecutionOutcome::Interrupted(cancel.reason()));
        }

        let outcome: HarnessTurnOutcome = match handle.await {
            Ok(out) => out,
            Err(err) => {
                let structured = StructuredError::new(
                    "InternalError",
                    format!("external harness task failed: {err}"),
                );
                self.fail_step(session, turn, state, structured.clone(), None, 0.0)
                    .await?;
                return Ok(ExecutionOutcome::Failed(structured));
            }
        };

        while let Ok(event) = rx.try_recv() {
            self.apply_harness_event(session, turn, &mut state, event, &mut usage_recorded)
                .await?;
        }

        self.close_reasoning(session, turn, &mut state).await?;
        self.close_text(session, turn, &mut state).await?;

        if let Some(new_acp_id) = outcome.acp_session_id.as_deref() {
            if raw_acp_session_id.as_deref() != Some(new_acp_id)
                || stored_acp_policy_sig.as_deref() != Some(policy_signature.as_str())
            {
                let mut meta = info.metadata.clone().unwrap_or_default();
                meta.insert(
                    escape_types::ACP_SESSION_ID_METADATA_KEY.to_owned(),
                    Value::String(new_acp_id.to_owned()),
                );
                meta.insert(
                    escape_types::ACP_POLICY_SIGNATURE_METADATA_KEY.to_owned(),
                    Value::String(policy_signature.clone()),
                );
                let _ = self
                    .inner
                    .config
                    .store
                    .patch_session(
                        session,
                        SessionPatch {
                            metadata: Some(Value::Object(meta)),
                            ..SessionPatch::default()
                        },
                    )
                    .await;
            }
        } else if !outcome.interrupted
            && (raw_acp_session_id.is_some() || stored_acp_policy_sig.is_some())
        {
            let mut meta = info.metadata.clone().unwrap_or_default();
            let removed_id = meta
                .remove(escape_types::ACP_SESSION_ID_METADATA_KEY)
                .is_some();
            let removed_sig = meta
                .remove(escape_types::ACP_POLICY_SIGNATURE_METADATA_KEY)
                .is_some();
            if removed_id || removed_sig {
                let metadata = if meta.is_empty() {
                    Value::Null
                } else {
                    Value::Object(meta)
                };
                let _ = self
                    .inner
                    .config
                    .store
                    .patch_session(
                        session,
                        SessionPatch {
                            metadata: Some(metadata),
                            ..SessionPatch::default()
                        },
                    )
                    .await;
            }
        }

        if outcome.interrupted {
            self.schedule_finalizer(session.to_owned(), turn.directory.clone(), state)
                .await;
            let reason = if cancel.is_cancelled() {
                cancel.reason()
            } else {
                escape_types::InterruptReason::User
            };
            return Ok(ExecutionOutcome::Interrupted(reason));
        }

        let tokens = Tokens {
            input: outcome.input_tokens,
            output: outcome.output_tokens,
            reasoning: outcome.reasoning_tokens,
            cache: CacheTokens {
                read: outcome.cache_read_tokens,
                write: 0,
            },
        };
        let outcome_cost = escape_types::serde_helpers::finite_f64(outcome.cost);
        if let Some(error) = outcome.error {
            self.fail_step(
                session,
                turn,
                state,
                error.clone(),
                (!usage_recorded).then_some(tokens),
                outcome_cost,
            )
            .await?;
            return Ok(ExecutionOutcome::Failed(error));
        }

        state.completed = Some(escape_types::now_millis());
        state.finish = Some(outcome.finish);
        state.raw_finish = outcome.raw_finish;
        if !usage_recorded
            && (tokens.input > 0
                || tokens.output > 0
                || tokens.reasoning > 0
                || tokens.cache.read > 0
                || outcome_cost > 0.0)
        {
            state.tokens = Some(tokens.clone());
            state.cost = Some(outcome_cost);
            self.inner
                .config
                .store
                .add_session_usage(
                    session,
                    outcome_cost,
                    tokens.input,
                    tokens.output,
                    tokens.reasoning,
                    tokens.cache.read,
                    tokens.cache.write,
                )
                .await?;
            self.emit(
                session,
                &turn.directory,
                SessionUsageUpdated {
                    session_id: Runtime::session_id(session),
                    cost: outcome_cost,
                    tokens: tokens.clone(),
                },
            )
            .await?;
        }
        let final_tokens = state.tokens.clone().unwrap_or(tokens);
        let final_cost =
            escape_types::serde_helpers::finite_f64(state.cost.unwrap_or(outcome_cost));
        self.persist_assistant(session, &state).await?;
        self.emit(
            session,
            &turn.directory,
            SessionStepEnded {
                session_id: Runtime::session_id(session),
                assistant_message_id: state.id.clone(),
                finish: outcome.finish,
                raw_finish: state.raw_finish.clone(),
                native: None,
                cost: final_cost,
                tokens: final_tokens,
                snapshot: None,
                files: None,
            },
        )
        .await?;

        Ok(ExecutionOutcome::Succeeded)
    }
}
