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
        include!("split_execute_01.rs")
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

include!("split_execute_02.rs");
