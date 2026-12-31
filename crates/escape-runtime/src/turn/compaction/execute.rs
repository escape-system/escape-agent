use std::sync::Arc;

use escape_llm::LlmMessage;
use escape_store::NewMessage;
use escape_types::payload::{
    SessionCompactionEnded, SessionCompactionStarted, SessionUsageUpdated,
};
use escape_types::{CompactionLevel, MessageId, ModelRef};
use serde_json::json;

use crate::runtime::{CancelToken, Runtime, RuntimeError};
use crate::subagent::settings::models_policy;
use crate::tokens;

use super::super::types::ResolvedTurn;
use super::failure::compaction_error_kind;
use super::microcompact_stale_tool_results;
use super::prepare::{
    compaction_summary_instruction_with_mission_state, strip_media_for_compaction,
};
use super::types::{
    COMPACTION_MAX_ATTEMPTS, CompactionAttempt, CompactionOutcome, CompactionRequest, RecordPolicy,
    event_reason, trigger_wire,
};

impl Runtime {
    /// Summarize `context` and persist the compaction.
    ///
    /// Model reporting: the completed compaction row and the
    /// `session.compaction.ended` payload both name the model that ACTUALLY
    /// produced the summary — the chain candidate that answered, which is not
    /// `turn.model_ref` when the chain advanced. That field is telemetry about
    /// what happened; it never means "the session's configured model". A
    /// compaction does not rewrite `session.model`, so the observer/repair path
    /// must read the configured model from the session row and use the
    /// compaction's `model` only to describe the summary's author.
    ///
    /// `request` carries the true cause ([`CompactionTrigger`]), the admitting
    /// inbox row (so `session.compaction.started` names the same id
    /// `session.inbox.delivered` retired) and the token evidence behind the
    /// decision. `reason` is derived from the trigger and kept for upstream
    /// compatibility only.
    #[allow(clippy::too_many_lines)]
    pub(super) async fn compact_with_note_tracked(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        context: &[LlmMessage],
        cancel: &Arc<CancelToken>,
        request: CompactionRequest<'_>,
        failure_recorded: &mut bool,
    ) -> Result<(), RuntimeError> {
        let CompactionRequest {
            trigger,
            level,
            note,
            inbox_id,
            estimate_tokens,
            trigger_tokens,
            ceiling_tokens,
        } = request;
        let reason = event_reason(trigger);
        let compaction_step = self.current_step(session).filter(|step| *step > 0);
        // Durable pre-compaction checkpoint (best effort): recovery/audit can
        // see the typed mission state before the summary replaces the context.
        if let Err(error) = self
            .write_checkpoint(session, "compaction", compaction_step)
            .await
        {
            tracing::warn!(
                session = %session,
                %error,
                "failed to write pre-compaction checkpoint"
            );
        }
        // Typed mission state comes from the durable ledger (including the
        // checkpoint just written), never from summary prose.
        let mission_state = self.compaction_mission_state(session).await;
        // Resolve the tree root and `keepID` before writing the durable
        // `"running"` compaction row, so pre-start store errors leave no
        // orphaned running row and are reported via `record_prestart_compaction_failure`.
        let root_id = self
            .inner
            .config
            .store
            .session_node(session)
            .await?
            .map_or_else(|| session.to_owned(), |node| node.root_id);
        let window_cap = trigger_tokens
            .filter(|t| *t > 0)
            .or_else(|| {
                (turn.context_window > 0).then(|| {
                    tokens::ceiling(turn.context_window, self.compaction_config().ceiling_tokens)
                })
            })
            .unwrap_or(u64::MAX);
        let keep_tokens = level.keep_tokens_for_window(self.compaction_keep_tokens(), window_cap);
        let keep_id = self.compaction_keep_id(session, keep_tokens).await?;
        let created = escape_types::now_millis();
        let id = MessageId::new();
        let mut running = json!({
            "time": {"created": created},
            "status": "running",
            "reason": reason,
            "trigger": trigger,
            "summary": "",
            "missionState": mission_state.clone()
        });
        if level != CompactionLevel::Standard {
            running["level"] = json!(level.as_str());
        }
        if let Some(keep_id) = &keep_id {
            running["keepID"] = json!(keep_id);
        }
        if let Some(inbox_id) = inbox_id {
            running["inboxID"] = json!(inbox_id);
        }
        if let Some(estimate) = estimate_tokens {
            running["estimateTokens"] = json!(estimate);
        }
        if let Some(trigger_tokens) = trigger_tokens {
            running["triggerTokens"] = json!(trigger_tokens);
        }
        if let Some(ceiling_tokens) = ceiling_tokens {
            running["ceilingTokens"] = json!(ceiling_tokens);
        }
        self.inner
            .config
            .store
            .append_message(NewMessage {
                id: id.as_str().to_owned(),
                session_id: session.to_owned(),
                kind: "compaction".to_owned(),
                data: running,
                time_created: created,
            })
            .await?;
        if let Err(error) = self
            .emit(
                session,
                &turn.directory,
                SessionCompactionStarted {
                    session_id: Runtime::session_id(session),
                    reason: reason.to_owned(),
                    input_id: Some(id.clone()),
                    inbox_id: inbox_id.map(|id| MessageId::from_wire(id.to_owned())),
                    trigger: Some(trigger),
                    estimate_tokens,
                    trigger_tokens,
                    ceiling_tokens,
                },
            )
            .await
        {
            *failure_recorded = true;
            let _ = self
                .fail_compaction(
                    session,
                    &turn.directory,
                    request,
                    &id,
                    created,
                    compaction_error_kind(&error),
                    &error.to_string(),
                )
                .await;
            return Err(error);
        }

        let system = if turn.system.is_empty() {
            crate::prompt::system_parts(
                turn.agent_system.as_deref(),
                &turn.tool_names,
                &turn.directory,
            )
        } else {
            turn.system.clone()
        };
        // The summary request carries the live box index so the model points at
        // keys instead of restating stable content (`docs/25-context-boxes.md`).
        let box_index = match self.box_index_rows_for(&root_id, session).await {
            Ok(rows) => crate::context_box::render_box_index(
                &root_id,
                &rows,
                crate::context_box::BOX_INDEX_MAX,
            ),
            Err(error) => {
                tracing::warn!(
                    session = %session,
                    error = %error,
                    "could not render the box index for the compaction prompt"
                );
                String::new()
            }
        };
        let summary_instruction = compaction_summary_instruction_with_mission_state(
            keep_id.as_deref(),
            trigger_wire(trigger),
            keep_tokens,
            &box_index,
            note,
            level,
            Some(&mission_state),
        );
        let (micro_keep_recent, micro_min_chars) = level.microcompact_params();
        let mut messages =
            microcompact_stale_tool_results(context, micro_keep_recent, micro_min_chars);
        strip_media_for_compaction(&mut messages);
        messages.push(LlmMessage::user(summary_instruction.clone()));
        // Compaction selects a model from `models.chains.compaction` (else
        // `models.chain`), then the turn's current model. Automatic model
        // fallback is disabled: it makes one attempt, and a candidate the
        // catalog cannot run is skipped without spending it. A key-level
        // failure still marks that key ([`Runtime::mark_compaction_key`]), so
        // the *next* turn picks another one instead of paying for the same dead
        // key again.
        let policy = models_policy(&self.inner.config.config);
        let candidates = self.compaction_candidates(turn);
        let mut attempted = 0_usize;
        let mut produced = None;
        for reference in &candidates {
            if attempted >= COMPACTION_MAX_ATTEMPTS {
                break;
            }
            // A reference the catalog cannot run is skipped without spending
            // the single attempt, so a retired entry does not stall compaction.
            let Some(model) = self.resolve_compaction_model(reference) else {
                tracing::debug!(
                    session = %session,
                    reference = %reference,
                    "skipping an unusable compaction model candidate"
                );
                continue;
            };
            // A candidate whose provider was never connected is skipped without
            // spending the single attempt, so a stale chain preference cannot
            // wedge compaction on a 401 while the session's own model works.
            if !self.compaction_candidate_connected(&model, turn).await {
                tracing::debug!(
                    session = %session,
                    reference = %reference,
                    "skipping an unconnected compaction model candidate"
                );
                continue;
            }
            attempted = attempted.saturating_add(1);
            let model_ref = ModelRef {
                id: model.model.id.clone(),
                provider_id: model.model.provider_id.clone(),
                variant: model.variant.as_ref().map(|variant| variant.id.clone()),
                credential_id: (turn.model_ref.provider_id == model.model.provider_id)
                    .then(|| turn.model_ref.credential_id.clone())
                    .flatten(),
            };
            let attempt = CompactionAttempt {
                session,
                turn,
                model: &model,
                context,
                messages: &messages,
                system: &system,
                cancel,
                input_id: &id,
            };
            match self.compaction_attempt(&attempt).await {
                CompactionOutcome::Produced { summary, usage } => {
                    let rendered = super::structured::format_summary_or_raw(&summary);
                    produced = Some((rendered, usage, model_ref));
                    break;
                }
                CompactionOutcome::Truncated { usage } => {
                    let (tokens, cost) = match self
                        .record_compaction_usage(session, &turn.directory, usage.as_ref())
                        .await
                    {
                        Ok(recorded) => recorded,
                        Err(error) => {
                            tracing::warn!(
                                session = %session,
                                %error,
                                "failed to persist billing usage for truncated compaction summary"
                            );
                            let tokens = usage.as_ref().map(super::super::types::tokens_from_usage);
                            let cost = usage
                                .as_ref()
                                .and_then(|u| u.cost.map(escape_types::serde_helpers::finite_f64));
                            (tokens, cost)
                        }
                    };
                    *failure_recorded = true;
                    self.fail_compaction_with_usage(
                        session,
                        &turn.directory,
                        request,
                        &id,
                        created,
                        "CompactionError",
                        "the model reached its output token limit while summarizing",
                        cost,
                        tokens,
                    )
                    .await?;
                    return Err(RuntimeError::Config(
                        "compaction summary reached output token limit".to_owned(),
                    ));
                }
                CompactionOutcome::Cancelled => {
                    *failure_recorded = true;
                    self.fail_compaction(
                        session,
                        &turn.directory,
                        request,
                        &id,
                        created,
                        "compaction.interrupted",
                        "compaction was cancelled",
                    )
                    .await?;
                    return Err(RuntimeError::Cancelled);
                }
                CompactionOutcome::Empty => {
                    let can_fallback = attempted < COMPACTION_MAX_ATTEMPTS
                        && policy
                            .fallback()
                            .allows(escape_llm::FailureKind::EmptyResponse);
                    if can_fallback {
                        self.model_health().mark(
                            &model_ref.to_reference(),
                            escape_llm::FailureKind::EmptyResponse,
                            escape_types::now_millis(),
                            None,
                        );
                        tracing::warn!(
                            session = %session,
                            model = %model_ref.to_reference(),
                            "compaction returned empty summary; trying fallback candidate"
                        );
                        continue;
                    }
                    *failure_recorded = true;
                    self.fail_compaction(
                        session,
                        &turn.directory,
                        request,
                        &id,
                        created,
                        "CompactionError",
                        "the summary was empty",
                    )
                    .await?;
                    return Err(RuntimeError::Config(
                        "compaction returned an empty summary".to_owned(),
                    ));
                }
                CompactionOutcome::Failed(failure) => {
                    // Record against the key that failed so the next turn
                    // rotates away from a dead key on the same model.
                    match failure.record {
                        RecordPolicy::ModelAndKey | RecordPolicy::KeyOnly => {
                            self.mark_compaction_key(
                                &model.provider.id,
                                failure.credential.as_ref(),
                                &failure.error,
                            );
                        }
                    }
                    let last = attempted >= COMPACTION_MAX_ATTEMPTS;
                    if last || !policy.fallback().allows(failure.kind) {
                        *failure_recorded = true;
                        self.fail_compaction(
                            session,
                            &turn.directory,
                            request,
                            &id,
                            created,
                            "CompactionError",
                            &failure.message,
                        )
                        .await?;
                        return Err(RuntimeError::Llm(failure.error));
                    }
                    tracing::debug!(
                        session = %session,
                        model = %model_ref.to_reference(),
                        kind = failure.kind.as_str(),
                        "compaction advanced to the next model candidate"
                    );
                }
            }
        }
        let Some((summary, usage, model_ref)) = produced else {
            *failure_recorded = true;
            self.fail_compaction(
                session,
                &turn.directory,
                request,
                &id,
                created,
                "CompactionError",
                "no compaction model candidate could be attempted",
            )
            .await?;
            return Err(RuntimeError::Config(
                "no compaction model candidate could be attempted".to_owned(),
            ));
        };
        // `model` is the model that ACTUALLY produced this summary, which is not
        // necessarily `turn.model_ref` when the chain advanced. It describes what
        // happened; `session.model` stays untouched by a compaction, so the
        // session's configured model is read from the session row, never from
        // this compaction field.
        let mut completed = json!({
            "time": {"created": created},
            "status": "completed",
            "reason": reason,
            "trigger": trigger,
            "model": model_ref,
            "summary": summary,
            "missionState": mission_state.clone()
        });
        if level != CompactionLevel::Standard {
            completed["level"] = json!(level.as_str());
        }
        if let Some(keep_id) = &keep_id {
            completed["keepID"] = json!(keep_id);
        }
        if let Some(inbox_id) = inbox_id {
            completed["inboxID"] = json!(inbox_id);
        }
        if let Some(estimate) = estimate_tokens {
            completed["estimateTokens"] = json!(estimate);
        }
        if let Some(trigger_tokens) = trigger_tokens {
            completed["triggerTokens"] = json!(trigger_tokens);
        }
        if let Some(ceiling_tokens) = ceiling_tokens {
            completed["ceilingTokens"] = json!(ceiling_tokens);
        }
        // Invalidate any upstream external harness session (e.g. `acpSessionID`)
        // so the next harness turn begins fresh with the compacted summary +
        // `keepID` tail instead of continuing the pre-compaction upstream state.
        //
        // This runs BEFORE the completed row commit: a durable completed
        // compaction row must imply the stale upstream ACP state was already
        // cleared, so no observer (and no kill -9 between the two commits) sees
        // a completed compaction paired with the old `acpSessionID`. If the
        // completed row commit fails, the prior metadata is restored best-effort.
        let cleared_acp_metadata = self.clear_acp_session_metadata(session).await;
        if let Err(error) = self
            .inner
            .config
            .store
            .update_message(session, id.as_str(), completed)
            .await
        {
            self.restore_acp_session_metadata(session, cleared_acp_metadata)
                .await;
            let error_text = error.to_string();
            let runtime_error: RuntimeError = error.into();
            *failure_recorded = true;
            if let Err(fail_err) = self
                .fail_compaction(
                    session,
                    &turn.directory,
                    request,
                    &id,
                    created,
                    compaction_error_kind(&runtime_error),
                    &error_text,
                )
                .await
            {
                tracing::warn!(
                    session = %session,
                    error = %fail_err,
                    "failed to emit compaction failure after completed row write failed"
                );
            }
            return Err(runtime_error);
        }
        let actor_handle = self
            .inner
            .actors
            .lock()
            .expect("actor map")
            .get(session)
            .cloned();
        if let Some(handle) = actor_handle {
            *handle.instructions.lock().expect("instruction set") = None;
        }
        // Expire temporary boxes only after the completed row is durable and
        // before `session.compaction.ended` is published. A failure is logged
        // and must not fail the compaction itself.
        //
        // The expiry is scoped to the compacting session and its descendants
        // (R3): a sibling subtree's temporary boxes are not part of this
        // compaction and must survive it.
        let owners = self.compaction_owner_sessions(session).await;
        if let Err(error) = self
            .inner
            .config
            .store
            .expire_temporary_boxes_for(&root_id, &owners)
            .await
        {
            tracing::warn!(
                session = %session,
                error = %error,
                "could not expire temporary context boxes after compaction"
            );
        }
        let (tokens, cost) = match self
            .record_compaction_usage(session, &turn.directory, usage.as_ref())
            .await
        {
            Ok(recorded) => recorded,
            Err(error) => {
                tracing::warn!(
                    session = %session,
                    %error,
                    "failed to persist billing usage for completed compaction summary"
                );
                let tokens = usage.as_ref().map(super::super::types::tokens_from_usage);
                let cost = usage
                    .as_ref()
                    .and_then(|u| u.cost.map(escape_types::serde_helpers::finite_f64));
                (tokens, cost)
            }
        };
        self.emit(
            session,
            &turn.directory,
            SessionCompactionEnded {
                session_id: Runtime::session_id(session),
                reason: reason.to_owned(),
                input_id: Some(id.clone()),
                model: Some(model_ref.clone()),
                native: None,
                text: summary,
                cost,
                tokens,
                inbox_id: inbox_id.map(|id| MessageId::from_wire(id.to_owned())),
                trigger: Some(trigger),
                before_tokens: estimate_tokens,
                after_tokens: self
                    .post_compaction_estimate(session, turn, estimate_tokens)
                    .await,
            },
        )
        .await?;
        // Durable post-compaction checkpoint (best effort) captures the state
        // after the summary replaced context. Failure paths never reach here,
        // so a failed compaction has exactly one pre checkpoint and one failed
        // lifecycle event pair.
        if let Err(error) = self
            .write_checkpoint(session, "compaction", compaction_step)
            .await
        {
            tracing::warn!(
                session = %session,
                %error,
                "failed to write post-compaction checkpoint"
            );
        }
        Ok(())
    }

    async fn record_compaction_usage(
        &self,
        session: &str,
        directory: &str,
        usage: Option<&escape_llm::Usage>,
    ) -> Result<(Option<escape_types::Tokens>, Option<f64>), RuntimeError> {
        let tokens = usage.map(super::super::types::tokens_from_usage);
        let cost = usage.and_then(|u| u.cost.map(escape_types::serde_helpers::finite_f64));
        if let Some(ref usage_tokens) = tokens {
            let cost_val = cost.unwrap_or(0.0);
            if cost_val > 0.0
                || usage_tokens.input > 0
                || usage_tokens.output > 0
                || usage_tokens.reasoning > 0
                || usage_tokens.cache.read > 0
                || usage_tokens.cache.write > 0
            {
                self.inner
                    .config
                    .store
                    .add_session_usage(
                        session,
                        cost_val,
                        usage_tokens.input,
                        usage_tokens.output,
                        usage_tokens.reasoning,
                        usage_tokens.cache.read,
                        usage_tokens.cache.write,
                    )
                    .await?;
                self.emit(
                    session,
                    directory,
                    SessionUsageUpdated {
                        session_id: Runtime::session_id(session),
                        cost: cost_val,
                        tokens: usage_tokens.clone(),
                    },
                )
                .await?;
            }
        }
        Ok((tokens, cost))
    }
}
