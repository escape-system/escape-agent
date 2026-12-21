//! The model half of the observer: one strict, tool-free JSON verdict call.

use std::sync::Arc;

use escape_llm::{LlmEvent, LlmMessage, LlmOptions, LlmRequest, ResolvedModel, SharedLlmClient};
use escape_observer::{BoxFuture, ObserverConfig, ObserverError, ObserverModel};
use escape_store::Store;
use futures_util::StreamExt;
use serde_json::Value;

use super::VERDICT_MAX_TOKENS;

/// The model half of the observer: one strict JSON request per tick.
#[derive(Debug)]
pub struct LlmObserverModel {
    client: Arc<SharedLlmClient>,
    model: ResolvedModel,
    store: Arc<Store>,
}

impl LlmObserverModel {
    /// Build a model over an already resolved provider/model pair.
    #[must_use]
    pub fn new(client: Arc<SharedLlmClient>, model: ResolvedModel, store: Arc<Store>) -> Self {
        Self {
            client,
            model,
            store,
        }
    }
}

/// Stored credentials for `provider` in rotation order (active row first).
async fn stored_credential_keys(store: &Store, provider: &str) -> Vec<Option<String>> {
    let pool = match store.credential_pool(provider).await {
        Ok(pool) => pool,
        Err(error) => {
            tracing::warn!(%error, provider, "could not read stored credentials");
            return vec![None];
        }
    };
    let mut keys: Vec<Option<String>> = pool
        .into_iter()
        .filter_map(|row| credential_key(&row.value).map(Some))
        .take(4)
        .collect();
    if keys.is_empty() {
        keys.push(None);
    }
    keys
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
        let keys = stored_credential_keys(&self.store, &self.model.provider.id).await;
        let system = vec![system];
        let messages = vec![LlmMessage::user(input)];
        let mut last_error = None;
        for (idx, api_key) in keys.into_iter().enumerate() {
            let options = LlmOptions {
                temperature: Some(0.0),
                max_output_tokens: Some(VERDICT_MAX_TOKENS),
                cache_key: Some("ses_observer".to_owned()),
                api_key,
                ..LlmOptions::default()
            };
            match stream_verdict(
                &self.client,
                self.model.clone(),
                system.clone(),
                messages.clone(),
                options.clone(),
            )
            .await
            {
                Ok(mut text) => {
                    if text.trim().is_empty() && self.model.variant.is_some() {
                        // High/max reasoning variants can exhaust `VERDICT_MAX_TOKENS`
                        // before emitting JSON. Retry once without variant override.
                        let mut plain = self.model.clone();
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
    let mut stream = client
        .0
        .stream(request)
        .await
        .map_err(|error| ObserverError::Model(error.to_string()))?;
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event {
            LlmEvent::TextDelta { delta } => text.push_str(&delta),
            LlmEvent::TextEnd { text: full } => text = full,
            LlmEvent::ProviderError { message } => {
                return Err(ObserverError::Model(message));
            }
            _ => {}
        }
    }
    Ok(text)
}

/// System prompt for supervision ticks: includes the full non-destructive
/// ladder (`notify`/`steer`/`requeue`/`checkpoint`) required before destructive
/// repairs, plus `id` and `last_progress_age_s` interpretation guidance.
fn system_prompt(nudge_max_chars: usize) -> String {
    format!(
        "You are a supervisor. Return ONLY the JSON verdict described. Do not use tools.\n\n\
         The user message is one compact JSON document about a running session tree \
         (goal, root, active strips with `id` and `last_progress_age_s`, recent strips, tree). \
         Prefer action \"none\" when `last_progress_age_s` is small (active progress is healthy).\n\
         Rules for fields:\n\
         - action is required: \"none\" | \"nudge\" | \"inspect\" | \"repair\" | \"goal_done\" | \"goal_blocked\" | \"goal_failed\"\n\
         - target is required except when action is \"none\"\n\
         - reason is required (at most 20 words)\n\
         - message is only for \"nudge\" (must be <= {nudge_max_chars} chars; omit for other actions)\n\
         - repair is only for \"repair\" (omit for other actions).\n\
           Non-destructive ladder kinds (use FIRST for stalled targets before destructive repairs): \
           `notify`, `steer`, `requeue`, `checkpoint`, `retry_tool`.\n\
           Destructive/escalation kinds: `cancel_tool` (never on `subagent`), `restart_subagent` (child sessions `depth > 0` only; never root), \
           `compact_context`, `switch_model`, `repost` (idle sessions only), \
           `request_budget_extension` (optional `args: {{\"steps\": 15}}` when progressing near stepCap).\n\
         - goal_evidence is only for \"goal_done\" (omit for other actions)\n\
         - A session whose latest settled execution was interrupted with reason \"user\" is stopped by the user. \
         Treat it as terminal: do not choose nudge, repost, or restart_subagent for that session or any of its descendants.\n\n\
         Reply with exactly one JSON object with only the applicable fields:\n\
         {{\"action\":\"none|nudge|inspect|repair|goal_done|goal_blocked|goal_failed\",\
         \"target\":\"session or tool-call id\",\
         \"reason\":\"why, at most 20 words\",\
         \"message\":\"nudge text, at most {nudge_max_chars} chars\",\
         \"repair\":{{\"kind\":\"notify|steer|requeue|checkpoint|retry_tool|cancel_tool|restart_subagent|compact_context|switch_model|repost|request_budget_extension\",\"args\":{{}}}},\
         \"goal_evidence\":[\"tool_call_id or message_id\"]}}"
    )
}

/// Dedicated system prompt for `check_goal` so the JSON contract matches
/// `escape_observer::goal::parse_goal_verdict` instead of the supervision schema.
fn goal_system_prompt() -> String {
    "You are a goal completion judge. Return ONLY one JSON object matching the schema requested in the user message. Do not use tools, do not emit markdown prose, and do not return supervisor actions (`{\"action\":...}`). Copy evidence IDs verbatim from the prompt."
        .to_owned()
}
