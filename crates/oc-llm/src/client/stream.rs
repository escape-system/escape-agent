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
                        state.pending.extend(state.decoder.event(event));
                    }
                    if state.decoder.is_finished() {
                        let events = state.parser.finish_reusing();
                        for event in events {
                            state.pending.extend(state.decoder.event(event));
                        }
                        state.pending.extend(state.decoder.finish());
                    }
                }
            }
        }
    }))
}

impl StreamState {
    fn close(&mut self) {
        let events = self.parser.finish_reusing();
        for event in events {
            self.pending.extend(self.decoder.event(event));
        }
        if self.decoder.had_completion() {
            self.pending.extend(self.decoder.finish());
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
