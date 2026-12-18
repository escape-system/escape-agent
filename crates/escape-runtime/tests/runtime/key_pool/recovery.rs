//! Transient stream failures: bounded retries and recovery without poisoning
//! the pool.

use std::sync::Arc;

use serde_json::json;

use super::helpers::seed_key;
use crate::support::*;

#[tokio::test]
async fn stream_closed_before_completion_rotates_and_retries_single_key() {
    let eof_event = escape_llm::LlmEvent::ProviderError {
        message: "provider stream closed before completion".to_owned(),
    };
    let harness = Harness::new(
        vec![
            Script::Events(vec![eof_event.clone()]),
            Script::Events(vec![eof_event]),
            text_script("recovered after transport drops"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_key(&harness, "cred_only", "sk-only", true).await;

    harness.prompt("recover stream").await;
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "events={:?} calls={} inbox={:?} msgs={:?}",
        harness.sink.kinds(),
        harness.model.calls(),
        harness.inbox().await,
        harness.messages().await
    );
    assert_eq!(harness.model.calls(), 3);
    let messages = harness.messages().await;
    let rows = assistants(&messages);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["finish"], "stop");
    assert!(rows[0].get("error").is_none(), "{}", rows[0]);

    // Transport rotation across two keys must not rewrite durable primary pointer.
    let two_key = Harness::new(
        vec![
            Script::Events(vec![escape_llm::LlmEvent::ProviderError {
                message: "provider stream closed before completion".to_owned(),
            }]),
            text_script("backup succeeded"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_key(&two_key, "cred_first", "sk-1", true).await;
    seed_key(&two_key, "cred_second", "sk-2", false).await;

    two_key.prompt("hi").await;
    assert!(two_key.sink.has("session.execution.succeeded"));
    let ids: Vec<String> = two_key
        .store
        .credential_pool("test")
        .await
        .expect("pool")
        .into_iter()
        .map(|r| r.id)
        .collect();
    assert_eq!(ids, vec!["cred_first", "cred_second"]);
}

/// Regression: a transient failure on a single-key provider recovers within
/// bounded retries and leaves the sole key healthy (not cooling) for the
/// following step or concurrent workers.
#[tokio::test]
async fn single_key_transient_rate_limit_recovers_without_poisoning_next_step() {
    let eof_event = escape_llm::LlmEvent::ProviderError {
        message: "provider stream closed before completion".to_owned(),
    };
    let harness = Harness::new(
        vec![
            Script::Events(vec![eof_event]),
            text_script("first reply recovered"),
            text_script("second turn healthy"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_key(&harness, "cred_only", "sk-only", true).await;

    harness.prompt("first").await;
    assert!(
        harness.sink.has("session.execution.succeeded"),
        "single-key transient failure retries and recovers: {:?}",
        harness.sink.kinds()
    );
    assert!(
        !harness.runtime.key_pool().is_cooling(
            "test",
            Some("cred_only"),
            escape_types::now_millis()
        ),
        "sole key must not remain poisoned in cooldown after recovery"
    );

    harness.prompt("second").await;
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 3);
    assert!(
        requests
            .iter()
            .all(|req| req.options.api_key.as_deref() == Some("sk-only")),
        "every request carries the real API key"
    );
}
