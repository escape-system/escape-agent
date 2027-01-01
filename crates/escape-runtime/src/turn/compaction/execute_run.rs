use std::sync::Arc;

use escape_llm::LlmMessage;
use escape_types::{MessageId, ModelRef};

use crate::runtime::{CancelToken, Runtime, RuntimeError};
use crate::subagent::settings::models_policy;

use super::super::types::ResolvedTurn;
use super::types::{
    COMPACTION_MAX_ATTEMPTS, CompactionAttempt, CompactionOutcome, CompactionRequest, RecordPolicy,
};

impl Runtime {
    #[allow(clippy::too_many_arguments, clippy::too_many_lines)]
    pub(super) async fn run_compaction_candidates(
        &self,
        session: &str,
        turn: &ResolvedTurn,
        context: &[LlmMessage],
        messages: &[LlmMessage],
        system: &[String],
        cancel: &Arc<CancelToken>,
        request: CompactionRequest<'_>,
        id: &MessageId,
        created: i64,
        failure_recorded: &mut bool,
    ) -> Result<(String, Option<escape_llm::Usage>, ModelRef), RuntimeError> {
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
                id: model.model.id.as_str().to_owned(),
                provider_id: model.model.provider_id.as_str().to_owned(),
                variant: model
                    .variant
                    .as_ref()
                    .map(|variant| variant.id.as_str().to_owned()),
                credential_id: (turn.model_ref.provider_id == model.model.provider_id)
                    .then(|| turn.model_ref.credential_id.clone())
                    .flatten(),
            };
            let attempt = CompactionAttempt {
                session,
                turn,
                model: &model,
                context,
                messages,
                system,
                cancel,
                input_id: id,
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
                        id,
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
                        id,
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
                        id,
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
                            id,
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
                id,
                created,
                "CompactionError",
                "no compaction model candidate could be attempted",
            )
            .await?;
            return Err(RuntimeError::Config(
                "no compaction model candidate could be attempted".to_owned(),
            ));
        };
        Ok((summary, usage, model_ref))
    }
}
