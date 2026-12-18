use escape_types::ModelRef;
use serde_json::Value;

use crate::runtime::Runtime;
use crate::subagent::settings::models_policy;

use super::super::types::ResolvedTurn;
use super::stream::read_compaction_summary;
use super::types::{CompactionAttempt, CompactionOutcome};

impl Runtime {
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
    pub(super) fn compaction_candidates(&self, turn: &ResolvedTurn) -> Vec<String> {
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
    pub(super) fn resolve_compaction_model(
        &self,
        reference: &str,
    ) -> Option<escape_llm::ResolvedModel> {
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

    pub(super) async fn compaction_attempt(
        &self,
        attempt: &CompactionAttempt<'_>,
    ) -> CompactionOutcome {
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
}
