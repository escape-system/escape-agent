use std::collections::VecDeque;
use std::time::{Duration, Instant};

use bytes::Bytes;
use futures_util::stream::{self, BoxStream, StreamExt};

use super::transport::format_error_chain;
use crate::event::{LlmEvent, LlmStream};
use crate::protocols::Decoder;
use crate::sse::SseParser;

pub(super) struct StreamState {
    pub(super) body: BoxStream<'static, Result<Bytes, reqwest::Error>>,
    pub(super) parser: SseParser,
    pub(super) decoder: Decoder,
    pub(super) pending: VecDeque<LlmEvent>,
    pub(super) chunk_timeout: Duration,
    pub(super) deadline: Option<Instant>,
    pub(super) finished: bool,
    pub(super) capture_body_model: bool,
    pub(super) requested_model: String,
    pub(super) served_model_emitted: bool,
}

pub(super) fn into_llm_stream(state: StreamState) -> LlmStream {
    Box::pin(stream::unfold(state, |mut state| async move {
        loop {
            if let Some(event) = state.pending.pop_front() {
                return Some((event, state));
            }
            if state.finished || state.decoder.is_finished() {
                return None;
            }
            let next = match read_chunk(&mut state).await {
                Ok(next) => next,
                Err(event) => {
                    if state.decoder.had_completion() {
                        state.close();
                    } else {
                        state.pending.push_back(event);
                    }
                    state.finished = true;
                    continue;
                }
            };
            match next {
                None => {
                    state.close();
                    state.finished = true;
                }
                Some(bytes) => {
                    let events = state.parser.push_reusing(&bytes);
                    for event in events {
                        let decoded = state.decoder.event(event);
                        extend_with_routing_meta(
                            &mut state.pending,
                            &state.decoder,
                            decoded,
                            state.capture_body_model,
                            &state.requested_model,
                            &mut state.served_model_emitted,
                        );
                    }
                    if state.decoder.is_finished() {
                        let events = state.parser.finish_reusing();
                        for event in events {
                            let decoded = state.decoder.event(event);
                            extend_with_routing_meta(
                                &mut state.pending,
                                &state.decoder,
                                decoded,
                                state.capture_body_model,
                                &state.requested_model,
                                &mut state.served_model_emitted,
                            );
                        }
                        let tail = state.decoder.finish();
                        extend_with_routing_meta(
                            &mut state.pending,
                            &state.decoder,
                            tail,
                            state.capture_body_model,
                            &state.requested_model,
                            &mut state.served_model_emitted,
                        );
                    }
                }
            }
        }
    }))
}

fn extend_with_routing_meta(
    pending: &mut VecDeque<LlmEvent>,
    decoder: &Decoder,
    events: Vec<LlmEvent>,
    capture_body_model: bool,
    requested_model: &str,
    served_model_emitted: &mut bool,
) {
    for event in events {
        if matches!(event, LlmEvent::Finish { .. }) {
            emit_body_model_meta(
                pending,
                decoder,
                capture_body_model,
                requested_model,
                served_model_emitted,
            );
        }
        pending.push_back(event);
    }
}

fn emit_body_model_meta(
    pending: &mut VecDeque<LlmEvent>,
    decoder: &Decoder,
    capture_body_model: bool,
    requested_model: &str,
    served_model_emitted: &mut bool,
) {
    if *served_model_emitted || !capture_body_model {
        return;
    }
    let Some(model) = decoder.response_model() else {
        return;
    };
    let is_auto_request =
        requested_model.eq_ignore_ascii_case(crate::fireworks::FIREWORKS_AUTO_MODEL_ID);
    if model.eq_ignore_ascii_case(crate::fireworks::FIREWORKS_AUTO_MODEL_ID)
        || (!is_auto_request && model == requested_model)
    {
        return;
    }
    *served_model_emitted = true;
    pending.push_back(LlmEvent::ResponseMeta {
        served_model: Some(model.to_owned()),
        trace_id: None,
    });
}

impl StreamState {
    fn close(&mut self) {
        let events = self.parser.finish_reusing();
        for event in events {
            let decoded = self.decoder.event(event);
            extend_with_routing_meta(
                &mut self.pending,
                &self.decoder,
                decoded,
                self.capture_body_model,
                &self.requested_model,
                &mut self.served_model_emitted,
            );
        }
        if self.decoder.had_completion() {
            let tail = self.decoder.finish();
            extend_with_routing_meta(
                &mut self.pending,
                &self.decoder,
                tail,
                self.capture_body_model,
                &self.requested_model,
                &mut self.served_model_emitted,
            );
        } else {
            let mut tail = self.decoder.finish();
            tail.retain(|event| !matches!(event, LlmEvent::Finish { .. }));
            self.pending.extend(tail);
            if !self
                .pending
                .iter()
                .any(|event| matches!(event, LlmEvent::ProviderError { .. }))
            {
                self.pending.push_back(LlmEvent::ProviderError {
                    message: "provider stream closed before completion".to_string(),
                });
            }
        }
    }
}

#[allow(
    clippy::result_large_err,
    reason = "stream read failures are returned as the already-public LlmEvent payload"
)]
async fn read_chunk(state: &mut StreamState) -> Result<Option<Bytes>, LlmEvent> {
    let limit = state.deadline.map_or(
        tokio::time::Instant::now() + state.chunk_timeout,
        |deadline| {
            tokio::time::Instant::from_std(deadline.min(Instant::now() + state.chunk_timeout))
        },
    );
    match tokio::time::timeout_at(limit, state.body.next()).await {
        Ok(Some(Ok(bytes))) => Ok(Some(bytes)),
        Ok(Some(Err(error))) => Err(LlmEvent::ProviderError {
            message: format!("stream read failed: {}", format_error_chain(&error)),
        }),
        Ok(None) => Ok(None),
        Err(_)
            if state
                .deadline
                .is_some_and(|deadline| Instant::now() >= deadline) =>
        {
            Err(LlmEvent::ProviderError {
                message: "provider stream exceeded its total timeout".to_string(),
            })
        }
        Err(_) => Err(LlmEvent::ProviderError {
            message: "provider stream chunk timed out".to_string(),
        }),
    }
}
