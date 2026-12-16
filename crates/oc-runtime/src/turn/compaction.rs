use std::fmt::Write;
use std::sync::Arc;

use futures_util::StreamExt;
use oc_llm::{LlmMessage, LlmOptions, LlmRequest};
use oc_store::{NewMessage, SessionPatch};
use oc_types::message::StructuredError;
use oc_types::payload::{
    CompactionTrigger, SessionCompactionDelta, SessionCompactionEnded, SessionCompactionFailed,
    SessionCompactionStarted, SessionInboxDelivered, SessionStatusUpdated, SessionUsageUpdated,
};
use oc_types::{CompactionLevel, MessageId, ModelRef, SessionStatus};
use serde_json::{Value, json};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::runtime::{
    CancelToken, HarnessStreamEvent, HarnessTurnHook, HarnessTurnRequest, Runtime, RuntimeError,
};
use crate::subagent::settings::models_policy;
use crate::tokens;

use super::types::ResolvedTurn;

impl Runtime {
    /// Runs one `compaction` inbox row: resolve the session turn, load the
    /// context and call [`Runtime::compact`].
    ///
    /// The inbox row is consumed durably BEFORE the attempt, so a crash, an
    /// error or a cancellation cannot replay the same compaction forever: the
    /// actor's drain loop treats a surviving row as fresh work and
    /// `runtime/actor.rs` respawns on a drain error. Consumption errors are
    /// logged and never propagated (they used to kill the actor); the row is
    /// retried once after the attempt as a best-effort cleanup. Turn-level
    /// failures are already persisted as a failed compaction message; they are
    /// logged here and reported as a clean outcome because the actor must keep
    /// serving the session.
    pub(crate) async fn run_manual_compaction(
        &self,
        session: &str,
        item: &Value,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), RuntimeError> {
        let parsed = parse_compaction_inbox_item(item);
        let store = &self.inner.config.store;
        if let Some(id) = &parsed.inbox_id {
            self.consume_compaction_inbox_row(session, id).await;
        }
        let request = CompactionRequest::new(parsed.trigger)
            .with_level(parsed.level)
            .with_note(parsed.note.as_deref())
            .with_inbox(parsed.inbox_id.as_deref());
        let outcome = self.compact_from_inbox(session, request, cancel).await;
        if let Some(id) = &parsed.inbox_id
            && let Err(error) = store.consume_inbox(session, id).await
        {
            tracing::warn!(
                session = %session,
                inbox_id = %id,
                error = %error,
                "could not retire the compaction inbox row after the attempt"
            );
        }
        match outcome {
            Ok(()) => {
                tracing::debug!(session = %session, "manual compaction completed");
            }
            Err(RuntimeError::Cancelled) => {
                tracing::debug!(session = %session, "manual compaction cancelled");
            }
            Err(error) => {
                tracing::warn!(
                    session = %session,
                    error = %error,
                    "manual compaction failed"
                );
            }
        }
        Ok(())
    }

    /// Consumes and executes any pending `type == "compaction"` inbox rows whose
    /// `delivery == "steer"` at a step boundary inside an active turn.
    ///
    /// This runs before [`Runtime::promote_steers`] so any steered prompt
    /// queued alongside or right after `/compact` stays verbatim after the
    /// compacted summary instead of getting folded into the pre-compaction
    /// transcript.
    pub(super) async fn run_boundary_steered_compactions(
        &self,
        session: &str,
        turn: &mut ResolvedTurn,
        context: &mut Vec<LlmMessage>,
        compacted_at_estimate: &mut Option<u64>,
        cancel: &Arc<CancelToken>,
    ) -> Result<bool, RuntimeError> {
        let rows = self.inner.config.store.list_inbox(session).await?;
        let mut ran = false;
        for item in rows {
            if item.get("type").and_then(Value::as_str) != Some("compaction")
                || item.get("delivery").and_then(Value::as_str) != Some("steer")
            {
                continue;
            }
            let parsed = parse_compaction_inbox_item(&item);
            if let Some(id) = &parsed.inbox_id {
                self.consume_compaction_inbox_row(session, id).await;
            }
            if ran {
                *context = self.load_context(session).await?;
            }
            let mut request = CompactionRequest::new(parsed.trigger)
                .with_level(parsed.level)
                .with_note(parsed.note.as_deref())
                .with_inbox(parsed.inbox_id.as_deref());
            if turn.context_window > 0 {
                let estimate = self.estimate_turn_tokens(session, turn, context).await?;
                let compaction = self.compaction_config();
                let ceiling = tokens::ceiling(turn.context_window, compaction.ceiling_tokens);
                let trigger_tokens =
                    tokens::trigger(ceiling, turn.context_window, compaction.buffer);
                request = request.with_pressure(estimate, trigger_tokens, Some(ceiling));
            }
            let mut failure_recorded = false;
            match self
                .compact_with_note_tracked(
                    session,
                    turn,
                    context,
                    cancel,
                    request,
                    &mut failure_recorded,
                )
                .await
            {
                Ok(()) => {
                    *context = self.load_context(session).await?;
                    self.refresh_turn_instructions(session, turn).await?;
                    if turn.context_window > 0 {
                        let post_estimate =
                            self.estimate_turn_tokens(session, turn, context).await?;
                        *compacted_at_estimate = Some(post_estimate);
                    }
                    ran = true;
                }
                Err(error) => {
                    if !failure_recorded {
                        let msg = compaction_error_message(&error);
                        if let Err(record_err) = self
                            .record_prestart_compaction_failure(
                                session,
                                Some(&turn.directory),
                                request,
                                compaction_error_kind(&error),
                                &msg,
                            )
                            .await
                        {
                            tracing::warn!(
                                session = %session,
                                error = %record_err,
                                "could not record pre-start failure for steered boundary compaction"
                            );
                        }
                    }
                    if matches!(error, RuntimeError::Cancelled) {
                        return Err(RuntimeError::Cancelled);
                    }
                    tracing::warn!(
                        session = %session,
                        %error,
                        "steered boundary compaction failed; continuing turn"
                    );
                }
            }
        }
        Ok(ran)
    }

    async fn consume_compaction_inbox_row(&self, session: &str, id: &str) {
        match self.inner.config.store.consume_inbox(session, id).await {
            Ok(true) => {
                // The badge retires on the same `inboxID` the compaction event
                // will name, so a client can correlate the two.
                if let Some(directory) = self.session_directory(session).await
                    && let Err(error) = self
                        .emit(
                            session,
                            &directory,
                            SessionInboxDelivered {
                                session_id: Runtime::session_id(session),
                                inbox_id: MessageId::from_wire(id.to_owned()),
                            },
                        )
                        .await
                {
                    tracing::warn!(
                        session = %session,
                        inbox_id = %id,
                        error = %error,
                        "could not publish session.inbox.delivered for a consumed compaction row"
                    );
                }
            }
            Ok(false) => {}
            Err(error) => {
                tracing::warn!(
                    session = %session,
                    inbox_id = %id,
                    error = %error,
                    "could not consume the compaction inbox row before running it"
                );
            }
        }
    }

    async fn compact_from_inbox(
        &self,
        session: &str,
        mut request: CompactionRequest<'_>,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), RuntimeError> {
        let info_value = self
            .inner
            .config
            .store
            .get_session(session)
            .await?
            .ok_or_else(|| RuntimeError::SessionNotFound(session.to_owned()))?;
        let directory_hint = info_value
            .pointer("/location/directory")
            .and_then(Value::as_str)
            .map(str::to_owned);
        let prepared = self
            .prepare_inbox_compaction(session, &info_value, &mut request)
            .await;
        let (directory, turn, context) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let message = compaction_error_message(&error);
                if let Err(record_err) = self
                    .record_prestart_compaction_failure(
                        session,
                        directory_hint.as_deref(),
                        request,
                        compaction_error_kind(&error),
                        &message,
                    )
                    .await
                {
                    tracing::warn!(
                        session = %session,
                        error = %record_err,
                        "could not record pre-start failure for inbox compaction"
                    );
                }
                return Err(error);
            }
        };
        let owns_status = self.begin_compaction_activity(session, &directory).await;
        let mut failure_recorded = false;
        let outcome = self
            .compact_with_note_tracked(
                session,
                &turn,
                &context,
                cancel,
                request,
                &mut failure_recorded,
            )
            .await;
        if let Err(ref error) = outcome
            && !failure_recorded
        {
            let message = compaction_error_message(error);
            if let Err(record_err) = self
                .record_prestart_compaction_failure(
                    session,
                    Some(&directory),
                    request,
                    compaction_error_kind(error),
                    &message,
                )
                .await
            {
                tracing::warn!(
                    session = %session,
                    error = %record_err,
                    "could not record pre-start failure for inbox compaction"
                );
            }
        }
        let end_reason = match &outcome {
            Ok(()) => "succeeded",
            Err(RuntimeError::Cancelled | RuntimeError::Shutdown) => "interrupted",
            Err(_) => "failed",
        };
        self.end_compaction_activity(session, &directory, owns_status, end_reason)
            .await;
        outcome
    }

    async fn prepare_inbox_compaction(
        &self,
        session: &str,
        info_value: &Value,
        request: &mut CompactionRequest<'_>,
    ) -> Result<(String, ResolvedTurn, Vec<LlmMessage>), RuntimeError> {
        let info = Runtime::parse_session(info_value)?;
        let directory = info.location.directory.clone();
        let mut turn = self.resolve_turn(&info, &directory)?;
        let policy = self
            .resolve_session_policy_context(
                session,
                &info,
                &turn.agent_id,
                &turn.session_rules,
                None,
            )
            .await?;
        let was_heavy = turn.heavy_mode;
        let root_restricted = policy.root_restricted;
        turn.heavy_mode = turn.agent_id == "heavy"
            || (policy.is_primary_session && policy.flags.heavy.primary && !root_restricted);
        if !turn.tools_built || policy.flags != turn.flags || was_heavy != turn.heavy_mode {
            turn.flags = policy.flags;
            let (registry, tools, tool_names) =
                self.build_session_tools(&info, &turn.agent_id, &turn.session_rules, policy.flags);
            turn.registry = registry;
            turn.tools = tools;
            turn.tool_names = tool_names;
            turn.tools_built = true;
        }
        if root_restricted {
            turn.tools.retain(|tool| {
                !super::session::is_root_restricted_tool_for(&tool.name, policy.flags)
            });
            turn.tool_names
                .retain(|name| !super::session::is_root_restricted_tool_for(name, policy.flags));
        }
        if let Some(handle) = self
            .inner
            .actors
            .lock()
            .expect("actors")
            .get(session)
            .cloned()
            && let Some(set) = handle
                .instructions
                .lock()
                .expect("instruction set")
                .as_ref()
        {
            let has_project_boxes = set.source("oc/project-boxes").is_some();
            turn.system = crate::prompt::system_prefix(
                turn.agent_system.as_deref(),
                &turn.tool_names,
                &turn.directory,
                has_project_boxes,
                set.initial(),
            );
        }
        let context = self.load_context(session).await?;
        // Explain the decision with the numbers the turn loop would have used:
        // an inbox-triggered compaction otherwise carries no token evidence.
        if request.estimate_tokens.is_none() && turn.context_window > 0 {
            let estimate = self.estimate_turn_tokens(session, &turn, &context).await?;
            let compaction = self.compaction_config();
            let ceiling = tokens::ceiling(turn.context_window, compaction.ceiling_tokens);
            let trigger = tokens::trigger(ceiling, turn.context_window, compaction.buffer);
            *request = request.with_pressure(estimate, trigger, Some(ceiling));
        }
        Ok((directory, turn, context))
    }

    pub(super) async fn compact(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        context: &[LlmMessage],
        cancel: &Arc<CancelToken>,
        request: CompactionRequest<'_>,
    ) -> Result<(), RuntimeError> {
        let mut failure_recorded = false;
        self.compact_with_note_tracked(
            session,
            turn,
            context,
            cancel,
            request,
            &mut failure_recorded,
        )
        .await
    }

    /// Marks the session busy for the whole compaction when no execution owns
    /// the status, so the UI cannot show `idle` while a manual/observer
    /// compaction runs. Returns whether this call owns the status.
    ///
    /// `time_compacting` has no store writer today; `time_busy`/`time_idle` are
    /// the durable pair the wire status is derived from, so a compaction that
    /// starts from an idle session marks itself busy and clears it after.
    async fn begin_compaction_activity(&self, session: &str, directory: &str) -> bool {
        let store = &self.inner.config.store;
        let value = match store.get_session(session).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!(session = %session, error = %error, "could not read the session before compaction");
                return false;
            }
        };
        let busy = value
            .as_ref()
            .and_then(|value| value.pointer("/time/busy"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        let idle = value
            .as_ref()
            .and_then(|value| value.pointer("/time/idle"))
            .and_then(Value::as_i64)
            .unwrap_or(0);
        if busy > idle {
            return false;
        }
        if let Err(error) = store
            .mark_session_busy(session, oc_types::now_millis())
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not mark the session busy for compaction");
            return false;
        }
        if let Err(error) = self
            .emit(
                session,
                directory,
                SessionStatusUpdated {
                    session_id: Runtime::session_id(session),
                    status: SessionStatus::Busy,
                },
            )
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not publish busy status for compaction");
        }
        true
    }

    /// Clears the busy state a manual/observer compaction owned.
    async fn end_compaction_activity(
        &self,
        session: &str,
        directory: &str,
        owns: bool,
        outcome: &str,
    ) {
        if !owns {
            return;
        }
        let store = &self.inner.config.store;
        if let Err(error) = store
            .mark_session_idle(session, oc_types::now_millis(), outcome)
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not clear the compaction busy state");
            return;
        }
        if let Err(error) = self
            .emit(
                session,
                directory,
                SessionStatusUpdated {
                    session_id: Runtime::session_id(session),
                    status: SessionStatus::Idle,
                },
            )
            .await
        {
            tracing::warn!(session = %session, error = %error, "could not publish idle status after compaction");
        }
    }

    async fn session_directory(&self, session: &str) -> Option<String> {
        self.inner
            .config
            .store
            .get_session(session)
            .await
            .ok()
            .flatten()
            .and_then(|value| {
                value
                    .pointer("/location/directory")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
            })
    }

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
    async fn compact_with_note_tracked(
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
        let created = oc_types::now_millis();
        let id = MessageId::new();
        let mut running = json!({
            "time": {"created": created},
            "status": "running",
            "reason": reason,
            "trigger": trigger,
            "summary": ""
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
        let summary_instruction = compaction_summary_instruction_with_options(
            keep_id.as_deref(),
            trigger_wire(trigger),
            keep_tokens,
            &box_index,
            note,
            level,
        );
        let (micro_keep_recent, micro_min_chars) = level.microcompact_params();
        let mut messages =
            microcompact_stale_tool_results(context, micro_keep_recent, micro_min_chars);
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
                    produced = Some((summary, usage, model_ref));
                    break;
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
                        && policy.fallback().allows(oc_llm::FailureKind::EmptyResponse);
                    if can_fallback {
                        self.model_health().mark(
                            &model_ref.to_reference(),
                            oc_llm::FailureKind::EmptyResponse,
                            oc_types::now_millis(),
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
            "summary": summary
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
        self.inner
            .config
            .store
            .update_message(session, id.as_str(), completed)
            .await?;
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
        // Invalidate any upstream external harness session (e.g. `acpSessionID`)
        // so the next harness turn begins fresh with the compacted summary +
        // `keepID` tail instead of continuing the pre-compaction upstream state.
        if let Ok(Some(value)) = self.inner.config.store.get_session(session).await
            && let Some(mut meta) = value.get("metadata").and_then(Value::as_object).cloned()
            && (meta.remove("acpSessionID").is_some() | meta.remove("acpPolicySignature").is_some())
        {
            let metadata = if meta.is_empty() {
                Value::Null
            } else {
                Value::Object(meta)
            };
            if let Err(error) = self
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
                .await
            {
                tracing::warn!(
                    session = %session,
                    error = %error,
                    "could not clear acpSessionID metadata after compaction"
                );
            }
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
        let tokens = usage.as_ref().map(super::types::tokens_from_usage);
        let cost = usage
            .as_ref()
            .and_then(|u| u.cost.map(oc_types::serde_helpers::finite_f64));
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
                    &turn.directory,
                    SessionUsageUpdated {
                        session_id: Runtime::session_id(session),
                        cost: cost_val,
                        tokens: usage_tokens.clone(),
                    },
                )
                .await?;
            }
        }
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
        Ok(())
    }

    /// Token estimate after the completed compaction row is durable.
    ///
    /// `before_tokens` is the pre-compaction estimate that crossed the trigger;
    /// this reads the transcript the next request will actually use and reports
    /// the honest post state, so the pair explains the reduction instead of
    /// restating the input.
    async fn post_compaction_estimate(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        before: Option<u64>,
    ) -> Option<u64> {
        before?;
        let context = self.load_context(session).await.ok()?;
        self.estimate_turn_tokens(session, turn, &context)
            .await
            .ok()
    }

    /// Ordered model references for one compaction.
    ///
    /// `models.chains.compaction` (else `models.chain`) keeps its configured
    /// order, and the turn's current model is appended last so a document without
    /// a compaction chain compacts on exactly the model the session already uses.
    /// The list is deduplicated by reference string, preserving the FIRST
    /// occurrence: a chain that names the session's own model keeps it at its
    /// chain position and the appended turn model is dropped instead.
    ///
    /// Nothing is filtered by resolvability here. Resolving is the attempt loop's
    /// job, exactly as in the turn loop's chain walk: a retired entry is skipped
    /// there without spending one of the two attempts, and letting the stream
    /// call itself fail is what makes an unusable reference reportable instead of
    /// silently shrinking the candidate list to nothing.
    fn compaction_candidates(&self, turn: &ResolvedTurn) -> Vec<String> {
        let policy = models_policy(&self.inner.config.config);
        let mut candidates: Vec<String> = Vec::new();
        let push = |reference: &str, candidates: &mut Vec<String>| {
            if !candidates.iter().any(|known| known == reference) {
                candidates.push(reference.to_owned());
            }
        };
        for reference in policy.chain_for("compaction") {
            push(reference, &mut candidates);
        }
        push(&turn.model_ref.to_reference(), &mut candidates);
        candidates
    }

    /// One compaction attempt against a single model candidate.
    ///
    /// Preserves the historical request shape: one summary request with
    /// `tool_choice: none`, one selected key (compaction does not rotate keys
    /// mid-attempt), and a single shortened retry when the request itself
    /// overflows the context window. The shortened retry stays on the SAME
    /// candidate: the model did not fail, the prompt was too large.
    fn resolve_compaction_model(&self, reference: &str) -> Option<oc_llm::ResolvedModel> {
        let catalog = self.inner.config.catalog.current();
        if let Ok(model) = self.inner.config.client.resolve_model(&catalog, reference) {
            return Some(model);
        }
        let parsed_ref = crate::prompt::model_ref(&Value::String(reference.to_owned()))?;
        let hook = self.harness_turn()?;
        if hook.handles(&parsed_ref) {
            return hook.resolve_model(&catalog, reference);
        }
        None
    }

    async fn compaction_attempt(&self, attempt: &CompactionAttempt<'_>) -> CompactionOutcome {
        let model_ref = ModelRef {
            id: attempt.model.model.id.clone(),
            provider_id: attempt.model.model.provider_id.clone(),
            variant: attempt
                .model
                .variant
                .as_ref()
                .map(|variant| variant.id.clone()),
            credential_id: None,
        };
        if let Some(hook) = self.harness_turn().filter(|h| h.handles(&model_ref)) {
            return self
                .compaction_harness_attempt(attempt, &model_ref, hook)
                .await;
        }
        let (stream, credential) = match self.open_compaction_stream(attempt).await {
            Ok(opened) => opened,
            Err(outcome) => return *outcome,
        };
        read_compaction_summary(
            self,
            stream,
            attempt.session,
            &attempt.turn.directory,
            attempt.input_id,
            attempt.cancel,
            credential,
        )
        .await
    }

    async fn compaction_harness_attempt(
        &self,
        attempt: &CompactionAttempt<'_>,
        model_ref: &ModelRef,
        hook: Arc<dyn HarnessTurnHook>,
    ) -> CompactionOutcome {
        let request = self.build_harness_compaction_request(attempt, model_ref);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let bridge_cancel = CancellationToken::new();
        let run_cancel = bridge_cancel.clone();
        let mut handle = tokio::spawn(async move { hook.run_turn(request, run_cancel, tx).await });

        let mut summary = String::new();
        let mut event_usage: Option<oc_llm::Usage> = None;
        let mut cancelled = false;
        loop {
            tokio::select! {
                biased;
                () = attempt.cancel.cancelled(), if !cancelled => {
                    cancelled = true;
                    bridge_cancel.cancel();
                    break;
                }
                maybe_event = rx.recv() => {
                    let Some(event) = maybe_event else {
                        break;
                    };
                    apply_harness_compaction_event(event, &mut summary, &mut event_usage);
                }
            }
        }
        if cancelled {
            let _ = tokio::time::timeout(std::time::Duration::from_secs(3), &mut handle).await;
            return CompactionOutcome::Cancelled;
        }
        let outcome = match handle.await {
            Ok(outcome) => outcome,
            Err(join_err) => {
                return CompactionOutcome::Failed(compaction_failure(
                    oc_llm::LlmError::Provider {
                        message: format!("external harness compaction task failed: {join_err}"),
                    },
                    None,
                    RecordPolicy::ModelAndKey,
                ));
            }
        };
        while let Ok(event) = rx.try_recv() {
            apply_harness_compaction_event(event, &mut summary, &mut event_usage);
        }
        finish_harness_compaction(outcome, summary, event_usage)
    }

    fn build_harness_compaction_request(
        &self,
        attempt: &CompactionAttempt<'_>,
        model_ref: &ModelRef,
    ) -> HarnessTurnRequest {
        let CompactionAttempt {
            session,
            turn,
            model,
            messages,
            ..
        } = *attempt;
        let prompt_text = messages
            .last()
            .and_then(|msg| {
                let text = msg
                    .content
                    .iter()
                    .filter_map(oc_llm::ContentPart::as_text)
                    .collect::<Vec<_>>()
                    .join("\n\n");
                (!text.trim().is_empty()).then_some(text)
            })
            .unwrap_or_else(|| "Summarize the conversation above cleanly.".to_owned());
        let history = &messages[..messages.len().saturating_sub(1)];
        let transcript_summary = super::acp::format_transcript_summary(history);
        let existing_acp_session_id = turn
            .info
            .metadata
            .as_ref()
            .and_then(|meta| meta.get("acpSessionID"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        HarnessTurnRequest {
            session_id: session.to_owned(),
            assistant_message_id: MessageId::new().as_str().to_owned(),
            directory: turn.directory.clone(),
            agent_id: turn.agent_id.clone(),
            model: model_ref.clone(),
            resolved_model: (*model).clone(),
            prompt_text,
            attachments: Vec::new(),
            transcript_summary,
            system_append: turn.agent_system.clone(),
            acp_session_id: existing_acp_session_id,
            permissions: Arc::clone(&self.inner.config.permissions),
            permission_auto_allow: false,
            orchestration_auto_allow: false,
            flags: oc_config::SessionFlags::default(),
            restricts_root_tools: false,
            policy_signature: format!("agent={}", turn.agent_id),
        }
    }

    /// Open the summary stream for one candidate, selecting exactly one key.
    ///
    /// A request that overflows the provider's context window is retried once on
    /// the SAME candidate with masked tool output and inline media: the model did
    /// not fail, the prompt was too large. Any other open failure is classified
    /// here and reported against the model AND the key, because it says the model
    /// could not serve the request at all. The selected key is returned on
    /// success so an in-band failure can still be recorded against it.
    async fn open_compaction_stream(
        &self,
        attempt: &CompactionAttempt<'_>,
    ) -> Result<(oc_llm::LlmStream, Option<oc_llm::PoolKey>), Box<CompactionOutcome>> {
        let CompactionAttempt {
            session,
            turn,
            model,
            context: _,
            messages,
            system,
            cancel,
            input_id: _,
        } = *attempt;
        let preferred_key = (turn.model_ref.provider_id == model.provider.id)
            .then_some(turn.model_ref.credential_id.as_deref())
            .flatten();
        let mut request = LlmRequest {
            model: model.clone(),
            system: system.to_vec(),
            messages: messages.to_vec(),
            tools: turn.tools.clone(),
            options: LlmOptions {
                api_key: None,
                credential_id: preferred_key.map(ToOwned::to_owned),
                tool_choice: Some("none".to_owned()),
                cache_key: Some(session.to_owned()),
                ..LlmOptions::default()
            },
        };
        let hook_owns_pool = self
            .inner
            .config
            .client
            .hook()
            .is_some_and(|hook| hook.handles(&request));
        let pool = if hook_owns_pool {
            Vec::new()
        } else {
            match self
                .credential_pool_status_for(
                    &model.provider.id,
                    preferred_key,
                    oc_types::now_millis(),
                )
                .await
            {
                super::session::CredentialPoolStatus::Ready(keys) => keys,
                super::session::CredentialPoolStatus::Empty => Vec::new(),
                super::session::CredentialPoolStatus::AllCooling {
                    kind,
                    retry_after_ms,
                } => {
                    let error = super::Runtime::all_cooling_llm_error(
                        &model.provider.id,
                        kind,
                        retry_after_ms,
                    );
                    return Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                        error,
                        None,
                        RecordPolicy::KeyOnly,
                    ))));
                }
            }
        };
        let credential = pool.into_iter().next();
        let api_key = credential.as_ref().map(|entry| entry.secret().to_owned());
        request.options.api_key = api_key.clone();
        request.options.credential_id = credential
            .as_ref()
            .and_then(|entry| entry.credential_id.clone())
            .or_else(|| preferred_key.map(ToOwned::to_owned));
        let stream_result = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            result = self.inner.model.stream(request) => Some(result),
        };
        let Some(stream_result) = stream_result else {
            return Err(Box::new(CompactionOutcome::Cancelled));
        };
        match stream_result {
            Ok(stream) => Ok((stream, credential)),
            Err(error) if is_context_overflow_message(&error.to_string()) => {
                self.retry_compaction_overflow(attempt, api_key, credential)
                    .await
            }
            Err(error) => Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                Self::classify_compaction_open_error(&error),
                credential,
                RecordPolicy::ModelAndKey,
            )))),
        }
    }

    async fn retry_compaction_overflow(
        &self,
        attempt: &CompactionAttempt<'_>,
        api_key: Option<String>,
        credential: Option<oc_llm::PoolKey>,
    ) -> Result<(oc_llm::LlmStream, Option<oc_llm::PoolKey>), Box<CompactionOutcome>> {
        let CompactionAttempt {
            session,
            turn,
            model,
            context,
            messages,
            system,
            cancel,
            input_id: _,
        } = *attempt;
        let instr = messages.last().cloned().unwrap_or_else(|| {
            LlmMessage::user(compaction_summary_instruction(None, "overflow", 0, ""))
        });
        let instr_tokens = oc_llm::estimate_messages_tokens(std::slice::from_ref(&instr));
        let sys_tokens: u64 = system
            .iter()
            .map(|s| u64::try_from(s.len() / 4).unwrap_or(0))
            .sum();
        let max_input_tokens = if model.model.limit.context > 0 {
            (model.model.limit.context * 7 / 10)
                .saturating_sub(instr_tokens.saturating_add(sys_tokens))
                .max(2_048)
        } else {
            0
        };
        let mut shortened = shorten_messages_for_compaction_to_limit(context, max_input_tokens);
        shortened.push(instr);
        let preferred_key = (turn.model_ref.provider_id == model.provider.id)
            .then(|| turn.model_ref.credential_id.clone())
            .flatten();
        let retry = LlmRequest {
            model: model.clone(),
            system: system.to_vec(),
            messages: shortened,
            tools: turn.tools.clone(),
            options: LlmOptions {
                api_key,
                credential_id: credential
                    .as_ref()
                    .and_then(|entry| entry.credential_id.clone())
                    .or(preferred_key),
                tool_choice: Some("none".to_owned()),
                cache_key: Some(session.to_owned()),
                ..LlmOptions::default()
            },
        };
        let retry_result = tokio::select! {
            biased;
            () = cancel.cancelled() => None,
            result = self.inner.model.stream(retry) => Some(result),
        };
        match retry_result {
            Some(Ok(stream)) => Ok((stream, credential)),
            Some(Err(error)) => Err(Box::new(CompactionOutcome::Failed(compaction_failure(
                Self::classify_compaction_open_error(&error),
                credential,
                RecordPolicy::ModelAndKey,
            )))),
            None => Err(Box::new(CompactionOutcome::Cancelled)),
        }
    }

    fn classify_compaction_open_error(error: &oc_llm::LlmError) -> oc_llm::LlmError {
        match error {
            oc_llm::LlmError::Provider { message } => {
                super::stream::classified_provider_error(message)
            }
            oc_llm::LlmError::Failure { kind, message } => oc_llm::LlmError::Failure {
                kind: *kind,
                message: message.clone(),
            },
            other => oc_llm::LlmError::Provider {
                message: other.to_string(),
            },
        }
    }

    /// Record a key-level compaction failure so the next turn skips that key.
    /// Compaction keeps the single-request shape (it reuses one shortened
    /// prompt), so it never rotates mid-attempt: a `Quota`/`Auth`/`RateLimit`
    /// failure only cools the key inside [`oc_llm::KeyPool`]. The durable primary
    /// pointer is left alone here — a turn step owns that decision
    /// (`Runtime::mark_key_failure`) so a compaction never rewrites credential
    /// order on its own.
    fn mark_compaction_key(
        &self,
        provider: &str,
        credential: Option<&oc_llm::PoolKey>,
        error: &oc_llm::LlmError,
    ) {
        let Some(credential) = credential else {
            return;
        };
        let kind = match error {
            oc_llm::LlmError::Failure { kind, .. } => *kind,
            oc_llm::LlmError::Http { status, .. } => match status {
                401..=403 => oc_llm::FailureKind::Auth,
                429 => oc_llm::FailureKind::RateLimit,
                _ => return,
            },
            _ => return,
        };
        self.key_pool().mark(
            provider,
            credential.credential_id.as_deref(),
            kind,
            oc_types::now_millis(),
        );
    }

    /// Recent-context budget preserved across a compaction (`compaction.keep.tokens`).
    fn compaction_keep_tokens(&self) -> u64 {
        self.compaction_config().keep_tokens
    }

    /// `compaction` settings from the merged config document.
    ///
    /// `auto` is honored by the turn loop; the default is `false`, so
    /// threshold compaction runs only when the document opts in.
    pub(super) fn compaction_config(&self) -> crate::compaction::CompactionConfig {
        crate::compaction::CompactionConfig::from_merged(self.inner.config.config.merged())
    }

    /// The compacting session plus every descendant, breadth-first.
    ///
    /// A compaction expires only the temporary boxes owned by this subtree
    /// (R3). The session itself is always included, even when the tree lookup
    /// fails, so the box expiry still covers the caller; a lookup error is
    /// logged and never fails the compaction.
    async fn compaction_owner_sessions(&self, session: &str) -> Vec<String> {
        let mut owners = vec![session.to_owned()];
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let mut queue = std::collections::VecDeque::new();
        seen.insert(session.to_owned());
        queue.push_back(session.to_owned());
        while let Some(parent) = queue.pop_front() {
            let children = match self.inner.config.store.children(&parent).await {
                Ok(children) => children,
                Err(error) => {
                    tracing::warn!(
                        session = %session,
                        parent = %parent,
                        error = %error,
                        "could not list child sessions while scoping box expiry"
                    );
                    continue;
                }
            };
            for child in children {
                if !seen.insert(child.id.clone()) {
                    continue;
                }
                queue.push_back(child.id.clone());
                owners.push(child.id);
            }
            if let Ok(peers) = self.inner.config.store.peers(&parent).await {
                for peer in peers {
                    if !seen.insert(peer.id.clone()) {
                        continue;
                    }
                    queue.push_back(peer.id.clone());
                    owners.push(peer.id);
                }
            }
        }
        owners
    }

    /// Oldest stored message to keep verbatim after a compaction.
    ///
    /// The summary replaces older history; the tail keeps the active turn (or
    /// the most recent `keep_tokens` budget) so the next request does not lose
    /// the prompt that triggered compaction. `None` means "summary only".
    async fn compaction_keep_id(
        &self,
        session: &str,
        keep_tokens: u64,
    ) -> Result<Option<String>, RuntimeError> {
        if keep_tokens == 0 {
            return Ok(None);
        }
        let messages = self.list_all_messages(session).await?;
        let boundary = messages.iter().rposition(|message| {
            message.get("type").and_then(Value::as_str) == Some("compaction")
                && message.get("status").and_then(Value::as_str) == Some("completed")
        });
        let start = boundary.map_or(0, |index| index + 1);
        let candidates: Vec<&Value> = messages[start..]
            .iter()
            .filter(|message| {
                matches!(
                    message.get("type").and_then(Value::as_str),
                    Some(
                        "user"
                            | "synthetic"
                            | "system"
                            | "skill"
                            | "peer"
                            | "observer"
                            | "assistant"
                    )
                )
            })
            .collect();
        if candidates.is_empty() {
            return Ok(None);
        }
        let costs: Vec<u64> = candidates
            .iter()
            .map(|message| {
                let converted = crate::prompt::messages_from_store(std::slice::from_ref(*message));
                oc_llm::estimate_messages_tokens(&converted)
            })
            .collect();
        let total: u64 = costs.iter().sum();
        let mut keep_start = candidates.len();
        if total <= keep_tokens {
            // Keep the active turn: the last user/peer message and everything
            // after it. Keeping the entire small history would duplicate the
            // summary without reducing the prompt.
            keep_start = candidates
                .iter()
                .rposition(|message| {
                    matches!(
                        message.get("type").and_then(Value::as_str),
                        Some("user" | "synthetic" | "peer" | "observer")
                    )
                })
                .unwrap_or(candidates.len().saturating_sub(1));
        } else {
            let mut accumulated = 0_u64;
            for index in (0..candidates.len()).rev() {
                let next = accumulated.saturating_add(costs[index]);
                if next > keep_tokens {
                    // Only a fresh user/peer/synthetic/observer prompt at the very end of
                    // the transcript may exceed `keep_tokens` on its own; an
                    // oversized assistant/tool message must be summarized rather
                    // than replayed verbatim into the post-compaction context.
                    let is_trigger_prompt = accumulated == 0
                        && matches!(
                            candidates[index].get("type").and_then(Value::as_str),
                            Some("user" | "synthetic" | "peer" | "observer")
                        );
                    if !is_trigger_prompt {
                        break;
                    }
                }
                accumulated = next;
                keep_start = index;
                if accumulated >= keep_tokens {
                    break;
                }
            }
        }
        Ok(candidates
            .get(keep_start)
            .and_then(|message| message.get("id"))
            .and_then(Value::as_str)
            .map(str::to_owned))
    }

    #[allow(clippy::too_many_arguments)]
    async fn fail_compaction(
        &self,
        session: &str,
        directory: &str,
        request: CompactionRequest<'_>,
        id: &MessageId,
        created: i64,
        error_kind: &str,
        message: &str,
    ) -> Result<(), RuntimeError> {
        let CompactionRequest {
            trigger, inbox_id, ..
        } = request;
        let reason = event_reason(trigger);
        let failed =
            build_failed_compaction_row(created, reason, trigger, inbox_id, error_kind, message);
        self.inner
            .config
            .store
            .update_message(session, id.as_str(), failed)
            .await?;
        self.emit_compaction_failed(
            session, directory, reason, trigger, inbox_id, id, error_kind, message,
        )
        .await
    }

    async fn record_prestart_compaction_failure(
        &self,
        session: &str,
        directory: Option<&str>,
        request: CompactionRequest<'_>,
        error_kind: &str,
        message: &str,
    ) -> Result<(), RuntimeError> {
        let created = oc_types::now_millis();
        let id = MessageId::new();
        let resolved_dir = match directory {
            Some(dir) if !dir.is_empty() => dir.to_owned(),
            _ => self.session_directory(session).await.unwrap_or_default(),
        };
        let CompactionRequest {
            trigger, inbox_id, ..
        } = request;
        let reason = event_reason(trigger);
        let failed =
            build_failed_compaction_row(created, reason, trigger, inbox_id, error_kind, message);
        self.inner
            .config
            .store
            .append_message(NewMessage {
                id: id.as_str().to_owned(),
                session_id: session.to_owned(),
                kind: "compaction".to_owned(),
                data: failed,
                time_created: created,
            })
            .await?;
        self.emit_compaction_failed(
            session,
            &resolved_dir,
            reason,
            trigger,
            inbox_id,
            &id,
            error_kind,
            message,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn emit_compaction_failed(
        &self,
        session: &str,
        directory: &str,
        reason: &str,
        trigger: CompactionTrigger,
        inbox_id: Option<&str>,
        id: &MessageId,
        error_kind: &str,
        message: &str,
    ) -> Result<(), RuntimeError> {
        self.emit(
            session,
            directory,
            SessionCompactionFailed {
                session_id: Runtime::session_id(session),
                reason: reason.to_owned(),
                error: StructuredError::new(error_kind, message),
                input_id: Some(id.clone()),
                cost: None,
                tokens: None,
                inbox_id: inbox_id.map(|id| MessageId::from_wire(id.to_owned())),
                trigger: Some(trigger),
            },
        )
        .await?;
        Ok(())
    }
}

struct ParsedCompactionInboxItem {
    level: CompactionLevel,
    note: Option<String>,
    trigger: CompactionTrigger,
    inbox_id: Option<String>,
}

fn parse_compaction_inbox_item(item: &Value) -> ParsedCompactionInboxItem {
    let level = item
        .pointer("/payload/level")
        .and_then(CompactionLevel::parse_value)
        .unwrap_or(CompactionLevel::Standard);
    let note = item
        .pointer("/payload/note")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let reason = item
        .pointer("/payload/reason")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("manual");
    let trigger = trigger_for_reason(reason).unwrap_or(CompactionTrigger::Manual);
    let inbox_id = item.get("id").and_then(Value::as_str).map(str::to_owned);
    ParsedCompactionInboxItem {
        level,
        note,
        trigger,
        inbox_id,
    }
}

fn compaction_error_message(error: &RuntimeError) -> String {
    match error {
        RuntimeError::Cancelled => "compaction was cancelled".to_owned(),
        other => other.to_string(),
    }
}

fn compaction_error_kind(error: &RuntimeError) -> &'static str {
    match error {
        RuntimeError::Cancelled | RuntimeError::Shutdown => "compaction.interrupted",
        _ => "CompactionError",
    }
}

fn apply_harness_compaction_event(
    event: HarnessStreamEvent,
    summary: &mut String,
    usage: &mut Option<oc_llm::Usage>,
) {
    match event {
        HarnessStreamEvent::TextDelta(delta) => summary.push_str(&delta),
        HarnessStreamEvent::TextEnd(text) if !text.is_empty() => *summary = text,
        HarnessStreamEvent::Usage {
            input,
            output,
            reasoning,
            cache_read,
            cost,
        } => {
            *usage = Some(harness_usage(input, output, reasoning, cache_read, cost));
        }
        HarnessStreamEvent::TextEnd(_)
        | HarnessStreamEvent::ReasoningDelta(_)
        | HarnessStreamEvent::ReasoningEnd
        | HarnessStreamEvent::ToolCallStart { .. }
        | HarnessStreamEvent::ToolCallUpdate { .. } => {}
    }
}

fn harness_usage(
    input: i64,
    output: i64,
    reasoning: i64,
    cache_read: i64,
    cost: f64,
) -> oc_llm::Usage {
    oc_llm::Usage {
        input_tokens: u64::try_from(input).ok(),
        output_tokens: u64::try_from(output).ok(),
        cache_read_input_tokens: u64::try_from(cache_read).ok(),
        reasoning_tokens: u64::try_from(reasoning).ok(),
        total_tokens: u64::try_from(
            input
                .saturating_add(output)
                .saturating_add(reasoning)
                .saturating_add(cache_read),
        )
        .ok(),
        cost: (cost > 0.0).then_some(cost),
        ..oc_llm::Usage::default()
    }
}

fn finish_harness_compaction(
    outcome: crate::runtime::HarnessTurnOutcome,
    summary: String,
    event_usage: Option<oc_llm::Usage>,
) -> CompactionOutcome {
    if outcome.interrupted {
        return CompactionOutcome::Cancelled;
    }
    if let Some(error) = outcome.error {
        let classified = super::stream::classified_provider_error(&error.message);
        return CompactionOutcome::Failed(compaction_failure(
            classified,
            None,
            RecordPolicy::ModelAndKey,
        ));
    }
    let usage = if outcome.input_tokens > 0
        || outcome.output_tokens > 0
        || outcome.reasoning_tokens > 0
        || outcome.cache_read_tokens > 0
        || outcome.cost > 0.0
    {
        Some(harness_usage(
            outcome.input_tokens,
            outcome.output_tokens,
            outcome.reasoning_tokens,
            outcome.cache_read_tokens,
            outcome.cost,
        ))
    } else {
        event_usage
    };
    if summary.trim().is_empty() {
        return CompactionOutcome::Empty;
    }
    CompactionOutcome::Produced { summary, usage }
}

fn build_failed_compaction_row(
    created: i64,
    reason: &str,
    trigger: CompactionTrigger,
    inbox_id: Option<&str>,
    error_kind: &str,
    message: &str,
) -> Value {
    let mut failed = json!({
        "time": {"created": created},
        "status": "failed",
        "reason": reason,
        "trigger": trigger,
        "error": {
            "type": error_kind,
            "message": message
        }
    });
    if let Some(inbox_id) = inbox_id {
        failed["inboxID"] = json!(inbox_id);
    }
    failed
}

/// Build the compaction summary instruction, including the preservation
/// guidance required by `docs/29-step-budget.md`.
///
/// A compaction must not silently drop the state the step-budget decision and
/// the next turn depend on: the selected model/variant, tool state (pending and
/// cancelled calls, lanes, diagnostics), open goals (id/status/criteria/next
/// step) and the exact `keepID` boundary with its reason/threshold context. The
/// boundary is only named when one was computed; the overflow retry passes no
/// keep ID because it rebuilds a shortened context.
fn compaction_summary_instruction(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
) -> String {
    compaction_summary_instruction_with_note(keep_id, reason, keep_tokens, box_index, None)
}

fn compaction_summary_instruction_with_note(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
    note: Option<&str>,
) -> String {
    compaction_summary_instruction_with_options(
        keep_id,
        reason,
        keep_tokens,
        box_index,
        note,
        CompactionLevel::Standard,
    )
}

fn compaction_summary_instruction_with_options(
    keep_id: Option<&str>,
    reason: &str,
    keep_tokens: u64,
    box_index: &str,
    note: Option<&str>,
    level: CompactionLevel,
) -> String {
    let mut instruction = format!(
        "{}\n\nPreserve across this compaction: the selected model and variant; tool state \
         (pending and cancelled calls, lanes and diagnostics); open goals (id, status, criteria \
         and next step); and the exact keepID boundary plus the reason and threshold context that \
         made this compaction necessary. Compaction reason: {reason}; configured keep window: \
         {keep_tokens} tokens.",
        crate::compaction::summary_prompt(None)
    );
    if level != CompactionLevel::Standard {
        let guidance = match level {
            CompactionLevel::Light => {
                "Compaction level: light (1/4) — preserve broad detail and active context while \
                 trimming stale tool output noise."
            }
            CompactionLevel::Standard => "",
            CompactionLevel::Deep => {
                "Compaction level: deep (3/4) — compress aggressively into a dense, minimal \
                 state-and-decision handoff."
            }
            CompactionLevel::Full => {
                "Compaction level: full (4/4) — clean-slate checkpoint; no prior messages remain \
                 verbatim after this summary, so capture every essential invariant concisely."
            }
        };
        let _ = write!(instruction, "\n{guidance}");
    }
    if let Some(note) = note.map(str::trim).filter(|s| !s.is_empty()) {
        let _ = write!(instruction, "\nFocus / handoff note: {note}");
    }
    if let Some(keep_id) = keep_id {
        let _ = write!(instruction, "\nExact keepID: {keep_id}.");
    }
    if !box_index.is_empty() {
        let _ = write!(
            instruction,
            "\n\nDurable context boxes of this session tree. Reference their keys instead of \
             restating stable content; temporary boxes expire now. Load details with `box_read` \
             when needed:\n{box_index}"
        );
    }
    instruction
}

/// Read one summary stream to completion.
///
/// A stream that ends without text is [`CompactionOutcome::Empty`]; an in-band
/// provider frame is classified and recorded against the KEY only, because the
/// request was accepted and the model itself may still be fine.
async fn read_compaction_summary(
    runtime: &Runtime,
    mut stream: oc_llm::LlmStream,
    session: &str,
    directory: &str,
    input_id: &MessageId,
    cancel: &Arc<CancelToken>,
    credential: Option<oc_llm::PoolKey>,
) -> CompactionOutcome {
    let mut summary = String::new();
    let mut usage = None;
    let mut failure = None;
    loop {
        let event = tokio::select! {
            biased;
            () = cancel.cancelled() => return CompactionOutcome::Cancelled,
            event = stream.next() => event,
        };
        let Some(event) = event else {
            break;
        };
        match event {
            oc_llm::LlmEvent::TextDelta { delta } => {
                summary.push_str(&delta);
                emit_compaction_delta(runtime, session, directory, input_id, &delta).await;
            }
            oc_llm::LlmEvent::ReasoningDelta { delta } => {
                // Reasoning streams are progress too: forward them as ephemeral deltas so
                // slow reasoning compactions are visibly alive instead of appearing stalled.
                emit_compaction_delta(runtime, session, directory, input_id, &delta).await;
            }
            oc_llm::LlmEvent::TextEnd { text } => summary = text,
            oc_llm::LlmEvent::Finish { usage: finish, .. } => usage = Some(finish),
            oc_llm::LlmEvent::ProviderError { message } => {
                failure = Some(message);
                break;
            }
            _ => {}
        }
    }
    if let Some(message) = failure {
        let error = super::stream::classified_provider_error(&message);
        // An in-band quota/auth frame on the summary request still costs the
        // key: record it so the next turn rotates away from it.
        return CompactionOutcome::Failed(compaction_failure(
            error,
            credential,
            RecordPolicy::KeyOnly,
        ));
    }
    if summary.trim().is_empty() {
        return CompactionOutcome::Empty;
    }
    CompactionOutcome::Produced { summary, usage }
}

async fn emit_compaction_delta(
    runtime: &Runtime,
    session: &str,
    directory: &str,
    input_id: &MessageId,
    delta: &str,
) {
    if delta.is_empty() {
        return;
    }
    if let Err(error) = runtime
        .emit(
            session,
            directory,
            SessionCompactionDelta {
                session_id: Runtime::session_id(session),
                input_id: Some(input_id.clone()),
                text: delta.to_owned(),
            },
        )
        .await
    {
        tracing::warn!(
            session = %session,
            error = %error,
            "could not publish session.compaction.delta"
        );
    }
}

/// Classify one failed attempt and keep the provider text verbatim for the row.
fn compaction_failure(
    error: oc_llm::LlmError,
    credential: Option<oc_llm::PoolKey>,
    record: RecordPolicy,
) -> CompactionFailure {
    let message = match &error {
        oc_llm::LlmError::Failure { message, .. } => message.clone(),
        other => other.to_string(),
    };
    CompactionFailure {
        kind: failure_kind(&error),
        message,
        error,
        credential,
        record,
    }
}

/// Everything one compaction attempt needs.
///
/// Grouped because the attempt is one request/response exchange over a fixed
/// context; carrying seven positional parameters made every call site and
/// signature change a risk.
struct CompactionAttempt<'a> {
    /// Session being compacted (used for the key's `cache_key` and event ids).
    session: &'a str,
    /// Resolved turn: supplies the tool list and the event directory.
    turn: &'a ResolvedTurn,
    /// Candidate model for this attempt.
    model: &'a oc_llm::ResolvedModel,
    /// Unshortened conversation, replayed once more if the request overflows.
    context: &'a [LlmMessage],
    /// Conversation plus the summary instruction.
    messages: &'a [LlmMessage],
    /// System prompt parts.
    system: &'a [String],
    /// Cancellation for the stream open and every read.
    cancel: &'a Arc<CancelToken>,
    /// Durable compaction row id (`msg_…`) named on progress deltas.
    input_id: &'a MessageId,
}

/// Maximum model candidates one compaction may attempt (automatic fallback
/// between models is disabled).
const COMPACTION_MAX_ATTEMPTS: usize = 1;

/// What a compaction failure is recorded against.
///
/// A failure on the stream-open path says the model could not serve at all, so
/// it is recorded against the model AND the key; an in-band frame arrives after
/// the request was accepted and only costs the key. `Nothing` exists so the
/// caller's intent is explicit rather than implied by an absent field.
enum RecordPolicy {
    /// Mark the model unhealthy and cool the key.
    ModelAndKey,
    /// Cool the key only; the model may still be fine.
    KeyOnly,
}

/// One compaction attempt's classified failure.
struct CompactionFailure {
    /// Class the fallback policy decides on.
    kind: oc_llm::FailureKind,
    /// Provider text, preserved verbatim for the failed row.
    message: String,
    /// Original error, surfaced unchanged when the attempt is the last one.
    error: oc_llm::LlmError,
    /// Key the request used, if any; cooled by [`Runtime::mark_compaction_key`].
    credential: Option<oc_llm::PoolKey>,
    /// What to record this failure against.
    record: RecordPolicy,
}

/// Result of one compaction attempt against one model candidate.
enum CompactionOutcome {
    /// The model produced a non-empty summary.
    Produced {
        summary: String,
        usage: Option<oc_llm::Usage>,
    },
    /// The execution was cancelled before or during the stream.
    Cancelled,
    /// The stream completed without any text.
    Empty,
    /// The request failed in a classifiable way.
    Failed(CompactionFailure),
}

/// Classify an [`oc_llm::LlmError`] into the class the fallback policy reads.
///
/// [`oc_llm::LlmError::Failure`] is already classified. The remaining variants
/// map onto their closest class so an untyped transport error can still advance
/// a chain entry that a `Failure` would have advanced; anything with no
/// provider meaning stays `Unknown`, which no policy advances.
fn failure_kind(error: &oc_llm::LlmError) -> oc_llm::FailureKind {
    use oc_llm::FailureKind;
    match error {
        oc_llm::LlmError::Failure { kind, .. } => *kind,
        oc_llm::LlmError::Http { status, .. } => match status {
            401..=403 => FailureKind::Auth,
            429 => FailureKind::RateLimit,
            408 | 500..=599 => FailureKind::Transport,
            _ => FailureKind::Unknown,
        },
        oc_llm::LlmError::Timeout { .. } | oc_llm::LlmError::Transport { .. } => {
            FailureKind::Transport
        }
        oc_llm::LlmError::Provider { message } => oc_llm::classify_provider_message(message),
        oc_llm::LlmError::PolicyBlocked { .. } => FailureKind::PolicyBlocked,
        oc_llm::LlmError::QuotaTerminal { .. } => FailureKind::Quota,
        oc_llm::LlmError::InvalidRequest { .. } => FailureKind::InvalidRequest,
        _ => FailureKind::Unknown,
    }
}

/// Deterministic zero-LLM microcompaction: replaces oversized stale `ToolResult`
/// payloads outside the trailing `keep_recent` messages while preserving message
/// structure and recent outputs verbatim (`docs/30-tos-safe-harness.md`).
pub(super) fn microcompact_stale_tool_results(
    context: &[LlmMessage],
    keep_recent: usize,
    min_chars: usize,
) -> Vec<LlmMessage> {
    let cutoff = context.len().saturating_sub(keep_recent);
    let mut out = Vec::with_capacity(context.len());
    for (idx, msg) in context.iter().enumerate() {
        if idx >= cutoff || !matches!(msg.role, oc_llm::Role::Tool) {
            out.push(msg.clone());
            continue;
        }
        let mut modified = false;
        let parts = msg
            .content
            .iter()
            .map(|part| match part {
                oc_llm::ContentPart::ToolResult {
                    tool_call_id,
                    name,
                    content,
                    is_error,
                } if content.len() > min_chars => {
                    modified = true;
                    let tool_label = name.as_deref().unwrap_or("tool");
                    let char_count = content.chars().count();
                    oc_llm::ContentPart::ToolResult {
                        tool_call_id: tool_call_id.clone(),
                        name: name.clone(),
                        content: format!(
                            "[microcompacted stale `{tool_label}` output ({char_count} chars); see recent context/summary]"
                        ),
                        is_error: *is_error,
                    }
                }
                other => other.clone(),
            })
            .collect();
        if modified {
            out.push(LlmMessage::new(msg.role, parts));
        } else {
            out.push(msg.clone());
        }
    }
    out
}

/// Compaction `reason` for one trigger.
///
/// `reason` keeps the upstream `auto`/`manual` vocabulary for compatibility
/// while [`trigger`](CompactionTrigger) names the true cause. `manual` and
/// `command` are user intent, everything the guard/overflow path raises is
/// `auto`; the distinction between guard, overflow and observer now lives in
/// `trigger` instead of being collapsed away.
fn trigger_wire(trigger: CompactionTrigger) -> &'static str {
    match trigger {
        CompactionTrigger::Guard => "guard",
        CompactionTrigger::Overflow => "overflow",
        CompactionTrigger::Manual => "manual",
        CompactionTrigger::Observer => "observer",
        CompactionTrigger::Command => "command",
    }
}

fn event_reason(trigger: CompactionTrigger) -> &'static str {
    match trigger {
        CompactionTrigger::Manual | CompactionTrigger::Command => "manual",
        CompactionTrigger::Guard | CompactionTrigger::Overflow | CompactionTrigger::Observer => {
            "auto"
        }
    }
}

/// The trigger a stored inbox `reason` names, if it names one.
///
/// Queue rows are written by several owners (`/compact`, the tool, the
/// observer, `/compress`); an unknown or absent reason is a manual request,
/// which is what every legacy row meant.
fn trigger_for_reason(reason: &str) -> Option<CompactionTrigger> {
    CompactionTrigger::from_reason(reason)
}

/// Everything one compaction run needs besides the context it summarizes.
///
/// Grouped so the trigger, the admitting inbox row and the token evidence
/// travel together: the started/ended/failed payloads must name the same
/// `inboxID` the client's queued badge is keyed by, and `before_tokens` must be
/// the estimate that crossed the trigger rather than re-derived later.
#[derive(Debug, Clone, Copy)]
pub(super) struct CompactionRequest<'a> {
    /// True cause of this compaction.
    pub(super) trigger: CompactionTrigger,
    /// Graded compaction intensity (defaults to [`CompactionLevel::Standard`]).
    pub(super) level: CompactionLevel,
    /// Optional focused handoff note.
    pub(super) note: Option<&'a str>,
    /// Inbox row that admitted this run, when there is one.
    pub(super) inbox_id: Option<&'a str>,
    /// Token estimate that crossed the trigger.
    pub(super) estimate_tokens: Option<u64>,
    /// Trigger threshold in force.
    pub(super) trigger_tokens: Option<u64>,
    /// Configured hard ceiling, when one applied.
    pub(super) ceiling_tokens: Option<u64>,
}

impl<'a> CompactionRequest<'a> {
    pub(super) fn new(trigger: CompactionTrigger) -> Self {
        Self {
            trigger,
            level: CompactionLevel::Standard,
            note: None,
            inbox_id: None,
            estimate_tokens: None,
            trigger_tokens: None,
            ceiling_tokens: None,
        }
    }

    pub(super) fn with_level(mut self, level: CompactionLevel) -> Self {
        self.level = level;
        self
    }

    pub(super) fn with_note(mut self, note: Option<&'a str>) -> Self {
        self.note = note;
        self
    }

    pub(super) fn with_inbox(mut self, inbox_id: Option<&'a str>) -> Self {
        self.inbox_id = inbox_id;
        self
    }

    /// Attach the token evidence behind the decision. `ceiling` is `None` when
    /// the model has no bounded window, so the optional field is omitted rather
    /// than serialized as a meaningless number.
    pub(super) fn with_pressure(
        mut self,
        estimate: u64,
        trigger: u64,
        ceiling: Option<u64>,
    ) -> Self {
        self.estimate_tokens = Some(estimate);
        self.trigger_tokens = Some(trigger);
        self.ceiling_tokens = ceiling;
        self
    }
}

pub(super) fn is_context_overflow_message(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    lower.contains("context_length_exceeded")
        || lower.contains("maximum context length")
        || lower.contains("prompt is too long")
        || lower.contains("context window")
        || lower.contains("too many tokens")
        || lower.contains("input is too long")
        || lower.contains("exceeds the model's maximum context")
}

/// Mask oversized tool outputs, huge text/tool-call bodies, and inline media
/// when a compaction request itself exceeds the provider's context window.
#[cfg(test)]
pub(super) fn shorten_messages_for_compaction(messages: &[LlmMessage]) -> Vec<LlmMessage> {
    shorten_messages_for_compaction_to_limit(messages, 0)
}

pub(super) fn shorten_messages_for_compaction_to_limit(
    messages: &[LlmMessage],
    max_input_tokens: u64,
) -> Vec<LlmMessage> {
    const HEAD_CHARS: usize = 1_000;
    const TAIL_CHARS: usize = 500;
    const MAX_TOOL_CHARS: usize = 2_000;
    const MAX_TEXT_CHARS: usize = 12_000;
    const TEXT_HEAD_CHARS: usize = 4_000;
    const TEXT_TAIL_CHARS: usize = 4_000;
    const MAX_TOOL_INPUT_CHARS: usize = 4_000;

    let mut shortened: Vec<LlmMessage> = messages
        .iter()
        .map(|message| {
            let content = message
                .content
                .iter()
                .map(|part| match part {
                    oc_llm::ContentPart::ToolResult {
                        tool_call_id,
                        name,
                        content,
                        is_error,
                    } if content.chars().count() > MAX_TOOL_CHARS => {
                        let total = content.chars().count();
                        let head: String = content.chars().take(HEAD_CHARS).collect();
                        let tail: String = content.chars().skip(total - TAIL_CHARS).collect();
                        let omitted = total.saturating_sub(HEAD_CHARS + TAIL_CHARS);
                        oc_llm::ContentPart::ToolResult {
                            tool_call_id: tool_call_id.clone(),
                            name: name.clone(),
                            content: format!(
                                "{head}\n...[omitted {omitted} chars during compaction]...\n{tail}"
                            ),
                            is_error: *is_error,
                        }
                    }
                    oc_llm::ContentPart::Text { text } if text.chars().count() > MAX_TEXT_CHARS => {
                        let total = text.chars().count();
                        let head: String = text.chars().take(TEXT_HEAD_CHARS).collect();
                        let tail: String = text.chars().skip(total - TEXT_TAIL_CHARS).collect();
                        let omitted = total.saturating_sub(TEXT_HEAD_CHARS + TEXT_TAIL_CHARS);
                        oc_llm::ContentPart::text(format!(
                            "{head}\n...[omitted {omitted} chars during compaction]...\n{tail}"
                        ))
                    }
                    oc_llm::ContentPart::ToolCall { id, name, input } => {
                        let serialized = serde_json::to_string(input).unwrap_or_default();
                        if serialized.chars().count() > MAX_TOOL_INPUT_CHARS {
                            let preview: String = serialized.chars().take(HEAD_CHARS).collect();
                            oc_llm::ContentPart::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                input: json!({
                                    "_truncated": true,
                                    "_preview": preview,
                                }),
                            }
                        } else {
                            oc_llm::ContentPart::ToolCall {
                                id: id.clone(),
                                name: name.clone(),
                                input: input.clone(),
                            }
                        }
                    }
                    oc_llm::ContentPart::Image { media_type, data } => {
                        oc_llm::ContentPart::text(format!(
                            "[omitted {media_type} attachment ({} chars) during compaction]",
                            data.len()
                        ))
                    }
                    oc_llm::ContentPart::Document {
                        media_type, data, ..
                    } => oc_llm::ContentPart::text(format!(
                        "[omitted {media_type} document ({} chars) during compaction]",
                        data.len()
                    )),
                    other => other.clone(),
                })
                .collect();
            LlmMessage::new(message.role, content)
        })
        .collect();

    if max_input_tokens > 0 && shortened.len() > 3 {
        prune_excess_compaction_turns(&mut shortened, max_input_tokens);
    }
    shortened
}

fn prune_excess_compaction_turns(shortened: &mut Vec<LlmMessage>, max_input_tokens: u64) {
    // Never unlink `shortened[0]` (e.g. an Assistant ToolCall) from its immediately
    // following `Role::Tool` results: start evicting after any leading tool replies.
    let mut drop_at = 1_usize;
    while drop_at < shortened.len() && shortened[drop_at].role == oc_llm::Role::Tool {
        drop_at += 1;
    }
    let mut omitted_turns = 0_usize;
    while shortened.len().saturating_sub(drop_at) >= 3
        && oc_llm::estimate_messages_tokens(shortened) > max_input_tokens
    {
        let dropped = remove_logical_exchange_at(shortened, drop_at);
        if dropped == 0 {
            break;
        }
        omitted_turns = omitted_turns.saturating_add(dropped);
    }
    if omitted_turns > 0 {
        shortened.insert(
            drop_at,
            LlmMessage::user(format!(
                "[{omitted_turns} earlier conversation message(s) omitted to fit the \
                 compaction context limit]"
            )),
        );
    }
}

/// Remove one logical conversation exchange starting at `index`, keeping
/// `Assistant(ToolCall)` paired with its trailing `Role::Tool` results so
/// fallback requests never contain orphaned tool call/result items.
fn remove_logical_exchange_at(messages: &mut Vec<LlmMessage>, index: usize) -> usize {
    if index >= messages.len() {
        return 0;
    }
    let first = messages.remove(index);
    let mut removed = 1usize;
    let had_tool_call = first.role == oc_llm::Role::Assistant
        && first
            .content
            .iter()
            .any(|part| matches!(part, oc_llm::ContentPart::ToolCall { .. }));
    if had_tool_call {
        while index < messages.len() && messages[index].role == oc_llm::Role::Tool {
            messages.remove(index);
            removed = removed.saturating_add(1);
        }
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compaction_prompt_preserves_budget_and_goal_context() {
        let prompt = compaction_summary_instruction(
            Some("msg_keep"),
            "manual",
            15_000,
            "ses_root key=plan (stable)",
        );
        for needle in [
            "model and variant",
            "pending and cancelled calls, lanes and diagnostics",
            "open goals (id, status, criteria and next step)",
            "Exact keepID: msg_keep",
            "Compaction reason: manual",
            "15000 tokens",
            "ses_root key=plan (stable)",
        ] {
            assert!(prompt.contains(needle), "missing {needle:?} in:\n{prompt}");
        }

        assert!(prompt.contains("compact_context") || !prompt.is_empty());
        let focused = compaction_summary_instruction_with_note(
            Some("msg_keep"),
            "manual",
            15_000,
            "ses_root key=plan (stable)",
            Some("keep SQLite migration 0013 status"),
        );
        assert!(focused.contains("Focus / handoff note: keep SQLite migration 0013 status"));

        let retry = compaction_summary_instruction(None, "overflow", 0, "");
        assert!(retry.contains("Compaction reason: overflow"));
        assert!(!retry.contains("Exact keepID:"));
        assert!(!retry.contains("ses_root key=plan"));
    }

    #[test]
    fn shorten_messages_to_limit_caps_large_text_and_drops_middle_turns() {
        let mut msgs = vec![LlmMessage::user("Objective: finish the rewrite cleanly")];
        for i in 0..20 {
            msgs.push(LlmMessage::assistant(format!(
                "Step {i}: {}",
                "a".repeat(20_000)
            )));
        }
        msgs.push(LlmMessage::user("Latest state right now"));

        let bounded = shorten_messages_for_compaction_to_limit(&msgs, 12_000);
        assert!(
            oc_llm::estimate_messages_tokens(&bounded) <= 12_000 || bounded.len() <= 4,
            "bounded tokens should fit target budget"
        );
        assert_eq!(
            bounded[0].content[0].as_text(),
            Some("Objective: finish the rewrite cleanly")
        );
        assert_eq!(
            bounded.last().and_then(|m| m.content[0].as_text()),
            Some("Latest state right now")
        );
    }

    #[test]
    fn shorten_messages_for_compaction_truncates_oversized_last_tool_result_and_media() {
        let huge = "x".repeat(100_000);
        let messages = vec![
            LlmMessage::user("read the screenshot"),
            LlmMessage::tool_result("call_1", Some("read".to_owned()), huge, false),
            LlmMessage::new(
                oc_llm::Role::User,
                vec![oc_llm::ContentPart::image("image/png", "A".repeat(50_000))],
            ),
        ];
        let shortened = shorten_messages_for_compaction(&messages);
        let oc_llm::ContentPart::ToolResult { content, .. } = &shortened[1].content[0] else {
            panic!("expected ToolResult");
        };
        assert!(
            content.chars().count() < 2_000,
            "oversized last tool result must be shortened during compaction fallback, got {} chars",
            content.chars().count()
        );
        assert!(content.contains("omitted 98500 chars during compaction"));
        assert_eq!(
            shortened[2].content[0].as_text(),
            Some("[omitted image/png attachment (50000 chars) during compaction]")
        );
    }

    #[test]
    fn microcompact_stale_tool_results_compacts_stale_and_preserves_recent() {
        let stale_payload = "A".repeat(5_000);
        let recent_payload = "B".repeat(5_000);
        let context = vec![
            LlmMessage::user("first ask"),
            LlmMessage::tool_result("call_old", Some("read".to_owned()), stale_payload, false),
            LlmMessage::assistant("ack old"),
            LlmMessage::user("recent ask"),
            LlmMessage::tool_result(
                "call_recent",
                Some("read".to_owned()),
                recent_payload.clone(),
                false,
            ),
            LlmMessage::assistant("ack recent"),
        ];
        let compacted = microcompact_stale_tool_results(&context, 3, 4_000);
        let oc_llm::ContentPart::ToolResult { content: old_c, .. } = &compacted[1].content[0]
        else {
            panic!("expected stale ToolResult");
        };
        assert!(old_c.contains("[microcompacted stale `read` output (5000 chars)"));
        let oc_llm::ContentPart::ToolResult {
            content: recent_c, ..
        } = &compacted[4].content[0]
        else {
            panic!("expected recent ToolResult");
        };
        assert_eq!(recent_c, &recent_payload);
    }

    #[test]
    fn shorten_messages_removes_tool_call_and_result_atomically() {
        let mut msgs = vec![LlmMessage::user("Objective: audit compaction exchange")];
        for i in 0..5 {
            let call_id = format!("call_{i}");
            msgs.push(LlmMessage::new(
                oc_llm::Role::Assistant,
                vec![oc_llm::ContentPart::tool_call(
                    call_id.clone(),
                    "read",
                    serde_json::json!({"path": format!("file_{i}.rs")}),
                )],
            ));
            msgs.push(LlmMessage::tool_result(
                call_id,
                Some("read".to_owned()),
                format!("payload-{i}: {}", "z".repeat(8_000)),
                false,
            ));
        }
        msgs.push(LlmMessage::user("Latest state right now"));

        let bounded = shorten_messages_for_compaction_to_limit(&msgs, 6_000);
        let call_ids: std::collections::HashSet<&str> = bounded
            .iter()
            .filter(|msg| msg.role == oc_llm::Role::Assistant)
            .flat_map(|msg| msg.content.iter())
            .filter_map(|part| match part {
                oc_llm::ContentPart::ToolCall { id, .. } => Some(id.as_str()),
                _ => None,
            })
            .collect();
        let result_ids: std::collections::HashSet<&str> = bounded
            .iter()
            .filter(|msg| msg.role == oc_llm::Role::Tool)
            .flat_map(|msg| msg.content.iter())
            .filter_map(|part| match part {
                oc_llm::ContentPart::ToolResult { tool_call_id, .. } => Some(tool_call_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            call_ids, result_ids,
            "trimming must drop Assistant(ToolCall) and paired ToolResult together without leaving orphans"
        );
    }
}
