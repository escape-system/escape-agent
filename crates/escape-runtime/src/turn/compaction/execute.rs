use std::sync::Arc;

use escape_llm::LlmMessage;
use escape_store::NewMessage;
use escape_types::payload::{SessionCompactionStarted, SessionUsageUpdated};
use escape_types::{CompactionLevel, MessageId};
use serde_json::json;

use crate::runtime::{CancelToken, Runtime, RuntimeError};
use crate::tokens;

use super::super::types::ResolvedTurn;
use super::failure::compaction_error_kind;
use super::microcompact_stale_tool_results;
use super::prepare::{
    compaction_summary_instruction_with_mission_state, strip_media_for_compaction,
};
use super::types::{CompactionRequest, event_reason, trigger_wire};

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

        let (summary, usage, model_ref) = self
            .run_compaction_candidates(
                session,
                turn,
                context,
                &messages,
                &system,
                cancel,
                request,
                &id,
                created,
                failure_recorded,
            )
            .await?;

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
        self.compact_finish(
            session,
            turn,
            request,
            failure_recorded,
            reason,
            compaction_step,
            root_id,
            created,
            id,
            summary,
            usage,
            model_ref,
            completed,
            cleared_acp_metadata,
        )
        .await
    }

    pub(super) async fn record_compaction_usage(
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
