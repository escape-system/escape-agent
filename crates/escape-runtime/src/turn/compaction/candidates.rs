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
        let hook = self.harness_turn_hook_for_ref(&parsed_ref)?;
        hook.resolve_model(&catalog, reference)
    }

    /// Whether a resolved compaction candidate can actually serve the request.
    ///
    /// A model the attached harness/transport hook owns is usable, and the
    /// session's own provider is always attempted. Any other candidate whose
    /// catalog provider declares credential env names (`provider.env`) is only
    /// usable when a stored or environment credential exists: a provider the
    /// operator never connected (for example a stale `models.chain` entry) is
    /// skipped without spending the single attempt, so compaction falls through
    /// to the session's own model instead of failing with a 401.
    pub(super) async fn compaction_candidate_connected(
        &self,
        model: &escape_llm::ResolvedModel,
        turn: &ResolvedTurn,
    ) -> bool {
        if turn.model_ref.provider_id == model.provider.id {
            return true;
        }
        let model_ref = ModelRef {
            id: model.model.id.as_str().to_owned(),
            provider_id: model.model.provider_id.as_str().to_owned(),
            variant: model
                .variant
                .as_ref()
                .map(|variant| variant.id.as_str().to_owned()),
            credential_id: None,
        };
        if self.model_uses_harness(&model_ref) {
            return true;
        }
        let probe = escape_llm::LlmRequest {
            model: model.clone(),
            system: Vec::new(),
            messages: Vec::new(),
            tools: Vec::new(),
            options: escape_llm::LlmOptions::default(),
        };
        if self
            .inner
            .config
            .client
            .hook()
            .is_some_and(|hook| hook.handles(&probe))
        {
            return true;
        }
        let catalog = self.inner.config.catalog.current();
        let declares_env = catalog
            .provider(&model.provider.id)
            .is_some_and(|provider| !provider.env.is_empty());
        if !declares_env {
            return true;
        }
        let preferred_key = (turn.model_ref.provider_id == model.provider.id)
            .then_some(turn.model_ref.credential_id.as_deref())
            .flatten();
        !matches!(
            self.credential_pool_status_for(
                &model.provider.id,
                preferred_key,
                escape_types::now_millis(),
            )
            .await,
            super::super::session::CredentialPoolStatus::Empty
        )
    }

    pub(super) async fn compaction_attempt(
        &self,
        attempt: &CompactionAttempt<'_>,
    ) -> CompactionOutcome {
        let model_ref = ModelRef {
            id: attempt.model.model.id.as_str().to_owned(),
            provider_id: attempt.model.model.provider_id.as_str().to_owned(),
            variant: attempt
                .model
                .variant
                .as_ref()
                .map(|variant| variant.id.as_str().to_owned()),
            credential_id: None,
        };
        if let Some(hook) = self.harness_turn_hook_for_ref(&model_ref) {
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
