use std::collections::VecDeque;
use std::time::Duration;

use bytes::Bytes;
use futures_util::stream::{self, StreamExt};

use super::stream::{StreamState, into_llm_stream};
use crate::catalog::Protocol;
use crate::event::{LlmEvent, LlmStream};
use crate::protocols::Decoder;
use crate::sse::SseParser;

fn collect_stream(chunks: Vec<&'static str>, protocol: Protocol) -> LlmStream {
    let body = stream::iter(
        chunks
            .into_iter()
            .map(|chunk| Ok::<Bytes, reqwest::Error>(Bytes::from_static(chunk.as_bytes()))),
    );
    into_llm_stream(StreamState {
        body: Box::pin(body),
        parser: SseParser::new(),
        decoder: Decoder::new(protocol),
        pending: VecDeque::new(),
        chunk_timeout: Duration::from_secs(5),
        deadline: None,
        finished: false,
    })
}

#[tokio::test]
async fn premature_eof_without_completion_emits_provider_error_not_stop() {
    let mut s = collect_stream(
        vec!["data: {\"choices\":[{\"delta\":{\"content\":\"half\"}}]}\n\n"],
        Protocol::OpenAiChat,
    );
    let mut events = Vec::new();
    while let Some(ev) = s.next().await {
        events.push(ev);
    }
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, LlmEvent::Finish { .. })),
        "unexpected Finish on premature EOF: {events:?}"
    );
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::ProviderError { message } if message.contains("closed before completion")
    )));
}

#[tokio::test]
async fn eof_after_finish_reason_without_done_marker_still_completes() {
    let mut s = collect_stream(
        vec![
            "data: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\n",
            "data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
        ],
        Protocol::OpenAiChat,
    );
    let mut events = Vec::new();
    while let Some(ev) = s.next().await {
        events.push(ev);
    }
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::Finish { reason, .. } if reason == "stop"
    )));
    assert!(
        !events
            .iter()
            .any(|event| matches!(event, LlmEvent::ProviderError { .. }))
    );
}
