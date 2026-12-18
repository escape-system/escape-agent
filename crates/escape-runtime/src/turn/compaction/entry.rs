use std::sync::Arc;

use escape_llm::LlmMessage;

use crate::runtime::{CancelToken, Runtime, RuntimeError};

use super::super::types::ResolvedTurn;
use super::types::CompactionRequest;

impl Runtime {
    pub(in crate::turn) async fn compact(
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

    /// Token estimate after the completed compaction row is durable.
    ///
    /// `before_tokens` is the pre-compaction estimate that crossed the trigger;
    /// this reads the transcript the next request will actually use and reports
    /// the honest post state, so the pair explains the reduction instead of
    /// restating the input.
    pub(super) async fn post_compaction_estimate(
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
}
