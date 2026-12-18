use std::sync::Arc;

use escape_llm::LlmMessage;
use escape_types::payload::SessionInboxDelivered;
use escape_types::{CompactionLevel, CompactionTrigger, MessageId};
use serde_json::Value;

use crate::runtime::{CancelToken, Runtime, RuntimeError};
use crate::tokens;

use super::super::types::ResolvedTurn;
use super::failure::{compaction_error_kind, compaction_error_message};
use super::types::{CompactionRequest, trigger_for_reason};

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
    pub(in crate::turn) async fn run_boundary_steered_compactions(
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
        let profile =
            crate::capability::profile_for_session(self, session, Some(&turn.agent_id)).await;
        if !turn.tools_built || policy.flags != turn.flags || was_heavy != turn.heavy_mode {
            turn.flags = policy.flags;
            let (registry, tools, tool_names) = self.build_session_tools_with_profile(
                &info,
                &turn.agent_id,
                &turn.session_rules,
                policy.flags,
                Some(&profile),
            );
            turn.registry = registry;
            turn.tools = tools;
            turn.tool_names = tool_names;
            turn.tools_built = true;
        } else {
            let (tools, tool_names) = self.render_session_tools(
                &turn.registry,
                &turn.agent_id,
                &turn.session_rules,
                Some(&profile),
            );
            turn.tools = tools;
            turn.tool_names = tool_names;
        }
        if root_restricted {
            turn.tools.retain(|tool| {
                !super::super::session::is_root_restricted_tool_for(&tool.name, policy.flags)
            });
            turn.tool_names.retain(|name| {
                !super::super::session::is_root_restricted_tool_for(name, policy.flags)
            });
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
