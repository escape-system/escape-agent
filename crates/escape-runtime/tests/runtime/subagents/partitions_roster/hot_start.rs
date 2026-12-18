//! Mid-stream hot-start delegation before the parent stream finishes.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

struct HotStartModel {
    gate_rx: std::sync::Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
    child_request_tx: std::sync::Mutex<Option<tokio::sync::oneshot::Sender<String>>>,
    step: std::sync::atomic::AtomicUsize,
}

impl escape_runtime::ModelClient for HotStartModel {
    fn stream(
        &self,
        request: escape_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<escape_llm::LlmStream, escape_llm::LlmError>>
    {
        use std::sync::atomic::Ordering;

        use escape_llm::{LlmEvent, Usage};
        use futures_util::StreamExt;
        use futures_util::stream;

        let call_index = self.step.fetch_add(1, Ordering::SeqCst);
        let session = request.options.cache_key.clone().unwrap_or_default();
        if call_index == 0 {
            let gate_rx = self.gate_rx.lock().expect("gate rx").take().expect("gate");
            let input = json!({
                "description": "hot start child",
                "prompt": "report hot status",
                "background": true,
            });
            let input_text = input.to_string();
            return Box::pin(async move {
                let head = stream::iter(vec![
                    LlmEvent::StepStart,
                    LlmEvent::ToolInputStart {
                        id: "call_hot_1".to_owned(),
                        name: "subagent".to_owned(),
                    },
                    LlmEvent::ToolInputDelta {
                        id: "call_hot_1".to_owned(),
                        delta: input_text.clone(),
                    },
                    LlmEvent::ToolInputEnd {
                        id: "call_hot_1".to_owned(),
                        text: input_text,
                    },
                    LlmEvent::ToolCall {
                        id: "call_hot_1".to_owned(),
                        name: "subagent".to_owned(),
                        input,
                    },
                ]);
                let tail = stream::once(async move {
                    let _ = gate_rx.await;
                    stream::iter(vec![
                        LlmEvent::TextStart,
                        LlmEvent::TextDelta {
                            delta: "delegated mid-stream".to_owned(),
                        },
                        LlmEvent::TextEnd {
                            text: "delegated mid-stream".to_owned(),
                        },
                        LlmEvent::Finish {
                            reason: "tool-calls".to_owned(),
                            usage: Usage::default(),
                        },
                    ])
                })
                .flatten();
                Ok(head.chain(tail).boxed())
            });
        }
        if let Some(tx) = self.child_request_tx.lock().expect("child tx").take() {
            let _ = tx.send(session);
        }
        let reply = if call_index == 1 {
            "child hot reply"
        } else {
            "parent final reply"
        };
        Box::pin(async move {
            Ok(stream::iter(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: reply.to_owned(),
                },
                LlmEvent::TextEnd {
                    text: reply.to_owned(),
                },
                LlmEvent::Finish {
                    reason: "stop".to_owned(),
                    usage: Usage::default(),
                },
            ])
            .boxed())
        })
    }
}

#[tokio::test]
async fn subagent_hot_starts_mid_stream_before_parent_finish() {
    use std::sync::Mutex;
    use std::sync::atomic::AtomicUsize;

    use escape_runtime::Runtime;

    let (gate_tx, gate_rx) = tokio::sync::oneshot::channel();
    let (child_request_tx, child_request_rx) = tokio::sync::oneshot::channel();
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let model = Arc::new(HotStartModel {
        gate_rx: Mutex::new(Some(gate_rx)),
        child_request_tx: Mutex::new(Some(child_request_tx)),
        step: AtomicUsize::new(0),
    });
    let runtime = Runtime::new_with_model_client(harness.config.clone(), model);
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                title: Some("Hot start session".to_owned()),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("title");

    harness.enqueue("delegate work").await;
    runtime.notify(&harness.session).await.expect("notify");

    // Child MUST spawn and hit its own LLM request BEFORE gate_tx releases parent's Finish!
    let child_session = tokio::time::timeout(EVENT_WAIT, child_request_rx)
        .await
        .expect("child must hot-start before parent stream finishes")
        .expect("child session id");
    assert_ne!(child_session, harness.session);

    let _ = gate_tx.send(());
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("parent idle");
    let children = child_sessions(&harness.store, &harness.session).await;
    assert_eq!(children.len(), 1);
    assert_eq!(children[0], child_session);
}
