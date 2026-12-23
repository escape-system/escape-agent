//! The model half of the observer: one strict, tool-free JSON verdict call.

use std::sync::{Arc, RwLock};
use std::time::Duration;

use escape_config::ConfigService;
use escape_llm::{
    CatalogCell, FailureKind, KeyPool, LlmEvent, LlmMessage, LlmOptions, LlmRequest, ResolvedModel,
    SharedLlmClient,
};
use escape_observer::{BoxFuture, ObserverConfig, ObserverError, ObserverModel};
use escape_store::Store;
use futures_util::StreamExt;
use serde_json::Value;

use super::{VERDICT_MAX_TOKENS, resolve_model};

/// Per-call hard timeout for one observer LLM verdict stream so a hung
/// provider stream cannot wedge the observer ticker task.
const OBSERVER_JUDGE_TIMEOUT: Duration = Duration::from_secs(25);
/// Crisp output cap for non-reasoning verdicts.
const VERDICT_PLAIN_MAX_TOKENS: u64 = 1024;

#[derive(Debug)]
struct LiveObserverSources {
    config: Arc<ConfigService>,
    catalog: Arc<CatalogCell>,
}

/// The model half of the observer: one strict JSON request per tick,
/// supporting hot-reloadable model resolution and `KeyPool`-aware credential
/// rotation.
#[derive(Debug)]
pub struct LlmObserverModel {
    client: Arc<SharedLlmClient>,
    model: RwLock<ResolvedModel>,
    store: Arc<Store>,
    key_pool: Option<Arc<KeyPool>>,
    live: Option<LiveObserverSources>,
}

impl LlmObserverModel {
    /// Build a model over an already resolved provider/model pair.
    #[must_use]
    pub fn new(client: Arc<SharedLlmClient>, model: ResolvedModel, store: Arc<Store>) -> Self {
        Self {
            client,
            model: RwLock::new(model),
            store,
            key_pool: None,
            live: None,
        }
    }

    /// Attach a shared [`KeyPool`] so judge calls skip cooling credentials and
    /// feed rate-limit/auth failures back into process-wide cooldown state.
    #[must_use]
    pub fn with_key_pool(mut self, key_pool: Arc<KeyPool>) -> Self {
        self.key_pool = Some(key_pool);
        self
    }

    /// Attach live [`ConfigService`] and [`CatalogCell`] sources so
    /// [`ObserverModel::refresh`] hot-reloads the judge model on config updates.
    #[must_use]
    pub fn with_live_sources(
        mut self,
        config: Arc<ConfigService>,
        catalog: Arc<CatalogCell>,
    ) -> Self {
        self.live = Some(LiveObserverSources { config, catalog });
        self
    }

    fn current_model(&self) -> ResolvedModel {
        self.model
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }
}

/// Stored credentials for `provider` in rotation order, prioritizing healthy
/// (non-cooling) keys when a [`KeyPool`] is attached.
async fn stored_credential_keys(
    store: &Store,
    provider: &str,
    key_pool: Option<&KeyPool>,
) -> Vec<(Option<String>, Option<String>)> {
    let pool = match store.credential_pool(provider).await {
        Ok(pool) => pool,
        Err(error) => {
            tracing::warn!(%error, provider, "could not read stored credentials");
            return vec![(None, None)];
        }
    };
    let now_ms = escape_types::now_millis();
    let mut healthy = Vec::new();
    let mut cooling = Vec::new();
    for row in pool {
        let Some(secret) = credential_key(&row.value) else {
            continue;
        };
        let is_cooling = key_pool.is_some_and(|kp| kp.is_cooling(provider, Some(&row.id), now_ms));
        if is_cooling {
            cooling.push((Some(row.id), Some(secret)));
        } else {
            healthy.push((Some(row.id), Some(secret)));
        }
    }
    let mut keys: Vec<(Option<String>, Option<String>)> =
        if healthy.is_empty() { cooling } else { healthy };
    keys.truncate(4);
    if keys.is_empty() {
        keys.push((None, None));
    }
    keys
}

fn classify_observer_error(message: &str) -> Option<FailureKind> {
    let lower = message.to_ascii_lowercase();
    if lower.contains("401") || lower.contains("403") || lower.contains("unauthorized") {
        Some(FailureKind::Auth)
    } else if lower.contains("429") || lower.contains("rate limit") || lower.contains("too many") {
        Some(FailureKind::RateLimit)
    } else if lower.contains("quota") || lower.contains("insufficient") {
        Some(FailureKind::Quota)
    } else if lower.contains("timeout") || lower.contains("timed out") || lower.contains("503") {
        Some(FailureKind::Transport)
    } else {
        None
    }
}

/// The usable key inside a tagged credential value: OAuth values use
/// `access_token`, other types `key`.
fn credential_key(value: &Value) -> Option<String> {
    let key = match value.get("type").and_then(Value::as_str) {
        Some("oauth") => value
            .get("access")
            .or_else(|| value.get("access_token"))
            .or_else(|| value.get("key")),
        _ => value
            .get("key")
            .or_else(|| value.get("access"))
            .or_else(|| value.get("access_token")),
    }
    .and_then(Value::as_str)
    .filter(|key| !key.is_empty())?;
    Some(key.to_owned())
}

impl LlmObserverModel {
    async fn run_prompt(&self, system: String, input: &str) -> Result<String, ObserverError> {
        let model = self.current_model();
        let keys =
            stored_credential_keys(&self.store, &model.provider.id, self.key_pool.as_deref()).await;
        let system = vec![system];
        let messages = vec![LlmMessage::user(input)];
        let max_tokens = if model.variant.is_some() {
            VERDICT_MAX_TOKENS
        } else {
            VERDICT_PLAIN_MAX_TOKENS
        };
        let mut last_error = None;
        for (idx, (cred_id, api_key)) in keys.into_iter().enumerate() {
            let options = LlmOptions {
                temperature: Some(0.0),
                max_output_tokens: Some(max_tokens),
                cache_key: Some("ses_observer".to_owned()),
                api_key,
                ..LlmOptions::default()
            };
            match stream_verdict(
                &self.client,
                model.clone(),
                system.clone(),
                messages.clone(),
                options.clone(),
            )
            .await
            {
                Ok(mut text) => {
                    if text.trim().is_empty() && model.variant.is_some() {
                        // High/max reasoning variants can exhaust `VERDICT_MAX_TOKENS`
                        // before emitting JSON. Retry once without variant override.
                        let mut plain = model.clone();
                        plain.variant = None;
                        if let Ok(retried) = stream_verdict(
                            &self.client,
                            plain,
                            system.clone(),
                            messages.clone(),
                            options,
                        )
                        .await
                        {
                            text = retried;
                        }
                    }
                    if !text.trim().is_empty() {
                        return Ok(text);
                    }
                    last_error = Some(ObserverError::Model(
                        "observer model returned no verdict text".to_owned(),
                    ));
                }
                Err(err) => {
                    if let Some(kp) = self.key_pool.as_deref()
                        && let Some(kind) = classify_observer_error(&err.to_string())
                    {
                        kp.mark(
                            &model.provider.id,
                            cred_id.as_deref(),
                            kind,
                            escape_types::now_millis(),
                        );
                    }
                    last_error = Some(err);
                }
            }
            if idx < 3 {
                tokio::time::sleep(std::time::Duration::from_millis(250)).await;
            }
        }
        Err(last_error.unwrap_or_else(|| {
            ObserverError::Model("observer model failed across credential pool".to_owned())
        }))
    }
}

impl ObserverModel for LlmObserverModel {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        cfg: &'a ObserverConfig,
    ) -> BoxFuture<'a, Result<String, ObserverError>> {
        let system = system_prompt(cfg.nudge_max_chars);
        Box::pin(async move { self.run_prompt(system, input).await })
    }

    fn judge_goal<'a>(
        &'a self,
        input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> BoxFuture<'a, Result<String, ObserverError>> {
        let system = goal_system_prompt();
        Box::pin(async move { self.run_prompt(system, input).await })
    }

    fn model_ref(&self) -> Option<String> {
        let model = self.current_model();
        let base = format!("{}/{}", model.provider.id, model.model.id);
        match model.variant.as_ref() {
            Some(variant) if !variant.id.is_empty() => Some(format!("{base}#{}", variant.id)),
            _ => Some(base),
        }
    }

    fn refresh(&self) {
        let Some(live) = &self.live else {
            return;
        };
        let observer_cfg = live
            .config
            .merged_arc()
            .get("observer")
            .cloned()
            .and_then(|v| serde_json::from_value::<ObserverConfig>(v).ok())
            .unwrap_or_default();
        let catalog = live.catalog.current();
        if let Some(next) = resolve_model(&live.config, &catalog, &self.client, &observer_cfg) {
            *self
                .model
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner) = next;
        }
    }
}

async fn stream_verdict(
    client: &SharedLlmClient,
    model: ResolvedModel,
    system: Vec<String>,
    messages: Vec<LlmMessage>,
    options: LlmOptions,
) -> Result<String, ObserverError> {
    let request = LlmRequest {
        model,
        system,
        messages,
        tools: Vec::new(),
        options,
    };
    let fut = async move {
        let mut stream = client
            .0
            .stream(request)
            .await
            .map_err(|error| ObserverError::Model(error.to_string()))?;
        let mut text = String::new();
        while let Some(event) = stream.next().await {
            match event {
                LlmEvent::TextDelta { delta } => text.push_str(&delta),
                LlmEvent::TextEnd { text: full } => {
                    if !full.is_empty() {
                        text = full;
                    }
                }
                LlmEvent::ProviderError { message } => {
                    return Err(ObserverError::Model(message));
                }
                _ => {}
            }
        }
        Ok(text)
    };
    tokio::time::timeout(OBSERVER_JUDGE_TIMEOUT, fut)
        .await
        .map_err(|_| {
            ObserverError::Model(format!(
                "observer judge stream timed out after {}s",
                OBSERVER_JUDGE_TIMEOUT.as_secs()
            ))
        })?
}

/// System prompt for supervision ticks: includes the full non-destructive
/// ladder (`notify`/`steer`/`requeue`/`checkpoint`) required before destructive
/// repairs, plus `id`, `last_progress_age_s`, `priorRepairs`, `lastRepairKind`,
/// and `budget` guidance to eliminate amnesia-driven duplicate spam.
fn system_prompt(nudge_max_chars: usize) -> String {
    format!(
        "You are a supervisor. Return ONLY one compact JSON verdict object. Do not use tools.\n\n\
         The user message is one compact JSON document about a running session tree \
         (goal, root, budget, active strips with `id`/`last_progress_age_s`/`priorRepairs`/`lastRepairKind`, recent strips with `state`, tree). \
         Prefer action \"none\" whenever `last_progress_age_s` is small, a session is `waiting_permission`/`retrying`, \
         or a strip only marginally passed `expect_s` (workspace `grep`/`glob` run up to 60s; `edit` includes post-edit LSP/radar).\n\
         Anti-spam rules:\n\
         - Never emit a second `notify` when `lastRepairKind` is already \"notify\" on that strip; choose \"none\" while waiting, or escalate to `steer`, then `cancel_tool`/`restart_subagent` only after sustained silence.\n\
         - Check `budget` (`used`/`limit`/`perTargetLimit`): do not waste repairs on a target already at `priorRepairs >= perTargetLimit`.\n\
         Rules for fields:\n\
         - action is required: \"none\" | \"nudge\" | \"inspect\" | \"repair\"\n\
         - target is required except when action is \"none\"\n\
         - reason is required (concise, at most 20 words)\n\
         - message is only for \"nudge\" (<= {nudge_max_chars} chars; omit for other actions)\n\
         - repair is only for \"repair\" (omit for other actions).\n\
           Non-destructive ladder kinds (use FIRST for stalled targets before destructive repairs): \
           `notify`, `steer`, `requeue` (failed idempotent tools/jobs only), `checkpoint`, `retry_tool`.\n\
           Destructive/escalation kinds: `cancel_tool` (never on `subagent`), `restart_subagent` (non-root sessions only), \
           `compact_context` (no prior notify required), `switch_model`, `repost` (idle sessions only), \
           `request_budget_extension` (optional `args: {{\"steps\": 15}}` when progressing near stepCap).\n\
         - A session whose latest settled execution was interrupted with reason \"user\" is stopped by the user. \
         Treat it and its descendants as terminal: never choose nudge, repost, or restart_subagent for them.\n\n\
         Reply with exactly one JSON object with only the applicable fields:\n\
         {{\"action\":\"none|nudge|inspect|repair\",\
         \"target\":\"session or tool-call id\",\
         \"reason\":\"why, at most 20 words\",\
         \"message\":\"nudge text, at most {nudge_max_chars} chars\",\
         \"repair\":{{\"kind\":\"notify|steer|requeue|checkpoint|retry_tool|cancel_tool|restart_subagent|compact_context|switch_model|repost|request_budget_extension\",\"args\":{{}}}}}}"
    )
}

/// Dedicated system prompt for `check_goal` so the JSON contract matches
/// `escape_observer::goal::parse_goal_verdict` instead of the supervision schema.
fn goal_system_prompt() -> String {
    "You are a goal completion judge. Return ONLY one JSON object matching the schema requested in the user message. Do not use tools, do not emit markdown prose, and do not return supervisor actions (`{\"action\":...}`). Copy evidence IDs verbatim from the prompt."
        .to_owned()
}
