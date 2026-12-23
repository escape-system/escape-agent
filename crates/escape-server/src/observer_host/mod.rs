//! Host implementations of the `escape-observer` collaborators.
//!
//! The observer loop lives in `escape-observer`; this module supplies the three
//! pieces it cannot own:
//!
//! - [`LlmObserverModel`] performs one strict, tool-free provider call and
//!   returns the raw JSON verdict text.
//! - [`BusObserverNotifier`] publishes `observer.*`/`goal.updated` events,
//!   persists the repair audit row and goal transitions, and rate-limits
//!   unavailable notices.
//! - [`build_for_state`] reads `observer.*` from the merged configuration,
//!   resolves the model and assembles an [`ObserverHandle`] the CLI attaches
//!   to the runtime.
//!
//! The observer is opt-in: without `observer.model` (or a digest-model
//! fallback) `build_for_state` returns `None` and logs one line. Credentials
//! are resolved per request — first from the store, then (inside the LLM
//! client) from the provider's environment variables — so a model whose
//! provider declares an environment credential still builds without that
//! variable, and a judge call without any usable credential fails open and
//! publishes `observer.unavailable`.

mod model;
mod notifier;

use std::fmt;
use std::sync::Arc;

use escape_config::ConfigService;
use escape_llm::{Catalog, KeyPool, Protocol, ResolvedModel, SharedLlmClient};
use escape_observer::{GoalConfig, GoalStore, ObserverConfig, ObserverEngine, SystemClock};
use escape_runtime::{RepairChannel, RepairCommand, StoreGoalStore};
use escape_store::Store;
use serde_json::{Value, json};
use tokio::sync::mpsc::UnboundedReceiver;

use crate::AppState;

pub use model::LlmObserverModel;
pub use notifier::BusObserverNotifier;

/// Maximum tokens the observer may spend on one verdict.
const VERDICT_MAX_TOKENS: u64 = 4096;

/// Minimum gap between two `observer.unavailable` events per root.
const UNAVAILABLE_NOTICE_INTERVAL_MS: i64 = 300_000;

/// Collaborators the CLI attaches to [`escape_runtime::Runtime`].
pub struct ObserverHandle {
    /// The observer loop.
    pub engine: Arc<ObserverEngine>,
    /// Goal persistence shared with the runtime ticker.
    pub goals: Arc<dyn GoalStore>,
    /// Repairs produced by the engine executor.
    pub repairs: UnboundedReceiver<RepairCommand>,
}

impl fmt::Debug for ObserverHandle {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ObserverHandle")
            .field("engine", &self.engine)
            .finish_non_exhaustive()
    }
}

/// Build the observer host from the merged configuration.
///
/// Returns `None` when the observer is disabled or has no usable model
/// reference, logging exactly once per startup attempt.
#[must_use]
pub fn build_for_state(
    state: &AppState,
    store: Arc<Store>,
    config: &ConfigService,
    catalog: &Catalog,
    client: Arc<SharedLlmClient>,
) -> Option<ObserverHandle> {
    let key_pool = state
        .runtime()
        .map(|runtime| Arc::clone(runtime.key_pool()));
    build_for_state_with_key_pool(state, store, config, catalog, client, key_pool)
}

/// Build the observer host with an explicit shared [`KeyPool`] when the
/// runtime has been constructed but not yet attached to [`AppState`].
#[must_use]
pub fn build_for_state_with_key_pool(
    state: &AppState,
    store: Arc<Store>,
    config: &ConfigService,
    catalog: &Catalog,
    client: Arc<SharedLlmClient>,
    key_pool: Option<Arc<KeyPool>>,
) -> Option<ObserverHandle> {
    let observer_config = parse_observer_config(config)?;
    let model = resolve_model(config, catalog, &client, &observer_config)?;
    let (executor, repairs) = RepairChannel::new();
    let directory = state.directory().to_string_lossy().into_owned();
    let notifier = Arc::new(BusObserverNotifier::new(
        state.bus().clone(),
        Arc::clone(&store),
        Arc::from(directory.as_str()),
    ));
    let mut observer_model = LlmObserverModel::new(client, model, Arc::clone(&store));
    if let Some(key_pool) = key_pool {
        observer_model = observer_model.with_key_pool(key_pool);
    }
    if let (Some(live_config), Some(live_catalog)) = (state.config(), state.catalog_cell()) {
        observer_model =
            observer_model.with_live_sources(Arc::clone(live_config), Arc::clone(live_catalog));
    }
    let engine = Arc::new(ObserverEngine::new(
        observer_config,
        Arc::new(SystemClock),
        Arc::new(observer_model),
        executor,
        notifier,
    ));
    let goals: Arc<dyn GoalStore> =
        Arc::new(StoreGoalStore::new(store).with_policy(parse_goal_config(config).into()));
    Some(ObserverHandle {
        engine,
        goals,
        repairs,
    })
}

fn parse_observer_config(config: &ConfigService) -> Option<ObserverConfig> {
    let value = config
        .merged_arc()
        .get("observer")
        .cloned()
        .unwrap_or_else(|| json!({}));
    match serde_json::from_value::<ObserverConfig>(value) {
        Ok(observer) if observer.enabled => Some(observer),
        Ok(_) => {
            tracing::debug!("observer disabled by configuration");
            None
        }
        Err(error) => {
            tracing::warn!(error = %error, "observer disabled: invalid observer configuration");
            None
        }
    }
}

fn parse_goal_config(config: &ConfigService) -> GoalConfig {
    config
        .merged_arc()
        .get("goal")
        .and_then(|value| serde_json::from_value::<GoalConfig>(value.clone()).ok())
        .unwrap_or_default()
}

/// Pick the first usable model reference and resolve it.
///
/// The chain mirrors `escape-cli`'s digest resolution and doc 08: `observer.model`,
/// then `observer.digest_model`, then `subagents.digest_model`, then the root
/// `model`. Each candidate is trimmed and an empty (or whitespace-only) value is
/// skipped, because the settings UI writes `""`/`null` when a field is cleared.
///
/// Resolution goes through [`SharedLlmClient::resolve_model`] rather than
/// [`Catalog::resolve`]: an attached transport hook (for example the Antigravity
/// gateway) owns models that the startup catalog snapshot does not contain, and
/// resolving through the client keeps such a model usable as the observer judge.
fn resolve_model(
    config: &ConfigService,
    catalog: &Catalog,
    client: &SharedLlmClient,
    observer: &ObserverConfig,
) -> Option<ResolvedModel> {
    let merged = config.merged_arc();
    let subagents_digest = merged
        .get("subagents")
        .and_then(|subagents| subagents.get("digest_model"))
        .and_then(Value::as_str);
    let root_model = config.model();
    // Explicit `models.chains.observer` wins over `observer.model`, which wins
    // over the global `models.chain` fallback.
    let models_policy = escape_runtime::models_policy(config);
    let explicit_role_chain: Vec<String> = models_policy.explicit_chain_for("observer").to_vec();
    let global_chain: Vec<String> = models_policy.global_chain().to_vec();
    let reference = explicit_role_chain
        .iter()
        .map(String::as_str)
        .chain(
            [
                observer.model.as_deref(),
                observer.digest_model.as_deref(),
                subagents_digest,
            ]
            .into_iter()
            .flatten(),
        )
        .chain(global_chain.iter().map(String::as_str))
        .chain(root_model.as_deref())
        .map(str::trim)
        .find(|candidate| !candidate.is_empty())
        .map(str::to_owned);
    let Some(reference) = reference else {
        tracing::info!("observer disabled: no model");
        return None;
    };
    let model = match client.resolve_model(catalog, &reference) {
        Ok(model) => model,
        Err(error) => {
            tracing::warn!(
                model = %reference,
                error = %error,
                "observer disabled: no model"
            );
            return None;
        }
    };
    if model.protocol == Protocol::Unsupported {
        tracing::warn!(
            model = %reference,
            "observer disabled: no model (unsupported protocol)"
        );
        return None;
    }
    // Credentials are resolved per request: the judge call reads the stored
    // credential and the LLM client falls back to the provider's environment
    // variables. A stored credential (or a missing one) is only knowable when
    // the judge call actually runs, so a missing env var alone must not
    // disable the observer; a failed call publishes `observer.unavailable`
    // instead.
    Some(model)
}

#[cfg(test)]
mod tests;
