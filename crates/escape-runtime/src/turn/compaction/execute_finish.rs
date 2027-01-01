use escape_types::payload::SessionCompactionEnded;
use escape_types::{MessageId, ModelRef};

use crate::runtime::{Runtime, RuntimeError};

use super::super::types::ResolvedTurn;
use super::failure::compaction_error_kind;
use super::types::CompactionRequest;

impl Runtime {
    #[allow(clippy::too_many_arguments)]
    pub(super) async fn compact_finish(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        request: CompactionRequest<'_>,
        failure_recorded: &mut bool,
        reason: &'static str,
        compaction_step: Option<u32>,
        root_id: String,
        created: i64,
        id: MessageId,
        summary: String,
        usage: Option<escape_llm::Usage>,
        model_ref: ModelRef,
        completed: serde_json::Value,
        cleared_acp_metadata: Option<serde_json::Value>,
    ) -> Result<(), RuntimeError> {
        let trigger = request.trigger;
        let inbox_id = request.inbox_id;
        let estimate_tokens = request.estimate_tokens;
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
}
