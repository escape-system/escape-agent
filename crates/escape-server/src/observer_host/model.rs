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

/// Stored credential for `provider` in store rotation order.
///
/// The order comes from [`Store::credential_pool`] — the single source of truth
/// (active row first, then ids ascending) that `escape-runtime` and `KeyPool` rotate
/// over — instead of a second private copy of the selection rule. Store failures
/// are logged and leave the provider's environment variables to the LLM client.
async fn stored_credential_key(store: &Store, provider: &str) -> Option<String> {
    let pool = match store.credential_pool(provider).await {
        Ok(pool) => pool,
        Err(error) => {
            tracing::warn!(%error, provider, "could not read stored credentials");
            return None;
        }
    };
    pool.into_iter().find_map(|row| credential_key(&row.value))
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

impl ObserverModel for LlmObserverModel {
    fn judge<'a>(
        &'a self,
        input: &'a str,
        cfg: &'a ObserverConfig,
    ) -> BoxFuture<'a, Result<String, ObserverError>> {
        Box::pin(async move {
            let api_key = stored_credential_key(&self.store, &self.model.provider.id).await;
            let system = vec![system_prompt(cfg.nudge_max_chars)];
            let messages = vec![LlmMessage::user(input)];
            let options = LlmOptions {
                temperature: Some(0.0),
                max_output_tokens: Some(VERDICT_MAX_TOKENS),
                cache_key: Some("ses_observer".to_owned()),
                api_key,
                ..LlmOptions::default()
            };
            let mut text = stream_verdict(
                &self.client,
                self.model.clone(),
                system.clone(),
                messages.clone(),
                options.clone(),
            )
            .await?;
            if text.trim().is_empty() && self.model.variant.is_some() {
                // High/max reasoning variants can exhaust `VERDICT_MAX_TOKENS`
                // on reasoning before emitting the JSON verdict. Retry once
                // without the variant override so the verdict is not starved.
                let mut plain = self.model.clone();
                plain.variant = None;
                text = stream_verdict(&self.client, plain, system, messages, options).await?;
            }
            if text.trim().is_empty() {
                return Err(ObserverError::Model(
                    "observer model returned no verdict text".to_owned(),
                ));
            }
            Ok(text)
        })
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

/// System prompt: static contract only, no transcript or tool data.
fn system_prompt(nudge_max_chars: usize) -> String {
    format!(
        "You are a supervisor. Return ONLY the JSON verdict described. Do not use tools.\n\n\
         The user message is one compact JSON document about a running session tree \
         (goal, root, active strips, recent strips, tree). Decide whether to intervene.\n\
         Rules for fields:\n\
         - action is required: \"none\" | \"nudge\" | \"inspect\" | \"repair\" | \"goal_done\" | \"goal_blocked\" | \"goal_failed\"\n\
         - target is required except when action is \"none\"\n\
         - reason is required (at most 20 words)\n\
         - message is only for \"nudge\" (must be <= {nudge_max_chars} chars; omit for other actions)\n\
         - repair is only for \"repair\" (omit for other actions). Allowed kinds: \
           `retry_tool`, `cancel_tool`, `restart_subagent`, `compact_context`, \
           `switch_model`, `repost`, `request_budget_extension` (optional `args: {{\"steps\": 15}}` \
           when a busy session near its stepCap is making real progress instead of thrashing)\n\
         - `restart_subagent` only targets a child session (`depth > 0`); never use it on the root session.\n\
         - goal_evidence is only for \"goal_done\" (omit for other actions)\n\
         - A session whose latest settled execution was interrupted with reason \"user\" is stopped by the user. \
         Treat it as terminal: do not choose nudge, repost, or restart_subagent for that session or any of its descendants. \
         Manual checks may inspect and report, but must not re-raise a stopped session.\n\n\
         Reply with exactly one JSON object with only the applicable fields:\n\
         {{\"action\":\"none|nudge|inspect|repair|goal_done|goal_blocked|goal_failed\",\
         \"target\":\"session or tool-call id\",\
         \"reason\":\"why, at most 20 words\",\
         \"message\":\"nudge text, at most {nudge_max_chars} chars\",\
         \"repair\":{{\"kind\":\"retry_tool|cancel_tool|restart_subagent|compact_context|switch_model|repost|request_budget_extension\",\"args\":{{}}}},\
         \"goal_evidence\":[\"tool_call_id or message_id\"]}}"
    )
}
