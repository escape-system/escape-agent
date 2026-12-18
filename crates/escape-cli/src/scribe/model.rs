use std::sync::Arc;

use escape_llm::{LlmEvent, LlmMessage, LlmOptions, LlmRequest, ResolvedModel, SharedLlmClient};
use escape_runtime::{ScribeError, ScribeFuture, ScribeModel};
use escape_store::Store;
use futures_util::StreamExt;

use super::credentials::stored_credential_key;

/// Output ceiling for one scribe completion.
pub(super) const SCRIBE_MAX_TOKENS: u64 = 4096;

/// A [`ScribeModel`] backed by the configured digest model.
#[derive(Debug, Clone)]
pub struct LlmScribe {
    client: Arc<SharedLlmClient>,
    pub(super) model: ResolvedModel,
    store: Arc<Store>,
}

impl LlmScribe {
    #[must_use]
    pub fn new(client: Arc<SharedLlmClient>, model: ResolvedModel, store: Arc<Store>) -> Self {
        Self {
            client,
            model,
            store,
        }
    }
}

impl ScribeModel for LlmScribe {
    fn complete<'a>(&'a self, prompt: &'a str) -> ScribeFuture<'a, Result<String, ScribeError>> {
        Box::pin(async move {
            let api_key = stored_credential_key(&self.store, &self.model.provider.id).await;
            let messages = vec![LlmMessage::user(prompt)];
            let options = LlmOptions {
                temperature: Some(0.0),
                max_output_tokens: Some(SCRIBE_MAX_TOKENS),
                cache_key: Some("ses_scribe".to_owned()),
                api_key,
                ..LlmOptions::default()
            };
            let mut text = stream_scribe(
                &self.client,
                self.model.clone(),
                messages.clone(),
                options.clone(),
            )
            .await?;
            if text.trim().is_empty() && self.model.variant.is_some() {
                let mut plain = self.model.clone();
                plain.variant = None;
                text = stream_scribe(&self.client, plain, messages, options).await?;
            }
            let text = text.trim();
            if text.is_empty() {
                return Err(ScribeError::Model(
                    "scribe model returned no text".to_owned(),
                ));
            }
            Ok(text.to_owned())
        })
    }
}

async fn stream_scribe(
    client: &SharedLlmClient,
    model: ResolvedModel,
    messages: Vec<LlmMessage>,
    options: LlmOptions,
) -> Result<String, ScribeError> {
    let request = LlmRequest {
        model,
        system: Vec::new(),
        messages,
        tools: Vec::new(),
        options,
    };
    let mut stream = client
        .0
        .stream(request)
        .await
        .map_err(|error| ScribeError::Model(error.to_string()))?;
    let mut text = String::new();
    while let Some(event) = stream.next().await {
        match event {
            LlmEvent::TextDelta { delta } => text.push_str(&delta),
            LlmEvent::TextEnd { text: full } => text = full,
            LlmEvent::ProviderError { message } => {
                return Err(ScribeError::Model(message));
            }
            _ => {}
        }
    }
    Ok(text)
}
