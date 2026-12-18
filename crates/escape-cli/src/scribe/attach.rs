use std::sync::Arc;

use escape_config::ConfigService;
use escape_llm::{Catalog, Protocol, SharedLlmClient};
use escape_store::Store;
use serde_json::Value;

use super::LlmScribe;

/// Build the scribe when a digest model resolves.
///
/// Returns `None` and logs once when no reference is configured or the
/// reference does not resolve into a supported protocol. `digest` keeps its
/// explicit "requires a scribe model" error in that case.
pub fn attach(
    config: &ConfigService,
    catalog: &Catalog,
    client: Arc<SharedLlmClient>,
    store: Arc<Store>,
) -> Option<LlmScribe> {
    let reference = digest_reference(config)?;
    // Resolve through the shared client, not the startup snapshot alone: a
    // transport hook (Antigravity) knows models discovered after the snapshot,
    // and an Antigravity-only digest model must still attach the scribe.
    let model = match client.resolve_model(catalog, &reference) {
        Ok(model) => model,
        Err(error) => {
            tracing::warn!(
                model = %reference,
                error = %error,
                "digest scribe disabled: the digest model does not resolve"
            );
            return None;
        }
    };
    if model.protocol == Protocol::Unsupported {
        tracing::warn!(
            model = %reference,
            "digest scribe disabled: unsupported provider protocol"
        );
        return None;
    }
    tracing::info!(
        model = %model.reference,
        "digest scribe attached"
    );
    Some(LlmScribe::new(client, model, store))
}

/// Model reference for `digest`: `models.chains.scribe` (else `models.chain`),
/// then `subagents.digest_model`, then `observer.digest_model`, then
/// `observer.model`.
///
/// The chain comes first so the Models tab owns the scribe like every other
/// role: a `models.chains.scribe` entry is the documented way to point digest
/// at a cheap model. It is read through the runtime's own parser
/// ([`escape_runtime::models_policy`]) so the scribe cannot disagree with the turn
/// loop about what the `models` section means.
pub(super) fn digest_reference(config: &ConfigService) -> Option<String> {
    let merged = config.merged();
    let observer = merged.get("observer");
    // `chain_for("scribe")` is already `models.chains.scribe` otherwise
    // `models.chain`; an empty chain falls through to the legacy keys below.
    let chain = escape_runtime::models_policy(config)
        .chain_for("scribe")
        .iter()
        .map(|reference| reference.trim())
        .find(|reference| !reference.is_empty())
        .map(str::to_owned);
    // Normalize each candidate before falling through: a present-but-null or
    // empty `subagents.digest_model` (the settings UI writes `null` when the
    // field is cleared) must not stop the chain before `observer.model`.
    let reference = chain.or_else(|| {
        [
            merged
                .get("subagents")
                .and_then(|subagents| subagents.get("digest_model")),
            observer.and_then(|observer| observer.get("digest_model")),
            observer.and_then(|observer| observer.get("model")),
        ]
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::trim)
        .find(|reference| !reference.is_empty())
        .map(str::to_owned)
    });
    let Some(reference) = reference else {
        tracing::warn!(
            "digest scribe disabled: no digest model configured \
             (models.chains.scribe, models.chain, subagents.digest_model, \
             observer.digest_model, observer.model)"
        );
        return None;
    };
    Some(reference)
}
