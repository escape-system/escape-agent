//! Exhausted pools: no model fallback and failure-health classification.

use std::sync::Arc;

use serde_json::json;

use super::helpers::{quota_failure, seed_key};
use crate::support::*;

/// Both keys spent: both keys are attempted on the same model and the turn
/// fails directly without switching to `models.chain`.
#[tokio::test]
async fn all_keys_exhausted_fails_without_model_fallback() {
    let harness = Harness::new(
        vec![quota_failure(), quota_failure()],
        Arc::new(AllowAll),
        json!({"models": {
            "chain": ["test/alpha", "test/beta"],
            "fallback": {"on": ["quota"], "max_hops": 2}
        }}),
        None,
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-primary", true).await;
    seed_key(&harness, "cred_backup", "sk-backup", false).await;

    harness.prompt("hi").await;
    harness.wait_for_event("session.execution.failed").await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        2,
        "both keys on alpha attempted, no chain fallback"
    );
    assert_eq!(requests[0].model.model.model_id, "alpha");
    assert_eq!(requests[1].model.model.model_id, "alpha");
    assert_eq!(
        harness.sink.count("session.model.fallback"),
        0,
        "model fallback is disabled: {:?}",
        harness.sink.kinds()
    );

    let messages = harness.messages().await;
    let rows = assistants(&messages);
    assert_eq!(
        rows.len(),
        1,
        "the exhausted pool fails on one assistant row: {rows:?}"
    );
    assert!(rows[0].get("error").is_some(), "{}", rows[0]);
}

/// Regression: when stored credentials exist and every key in the pool is
/// cooling (for example a single `OpenCode` Go key after HTTP 429), `stream_step`
/// must fail cleanly with the cooldown error rather than falling back to
/// `api_key: None` (`HTTP 401: OpenCode Go requires an API key`).
#[tokio::test]
async fn all_keys_cooling_never_sends_unauthenticated_request() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    seed_key(&harness, "cred_only", "sk-secret", true).await;
    harness.runtime.key_pool().mark(
        "test",
        Some("cred_only"),
        escape_llm::FailureKind::RateLimit,
        escape_types::now_millis(),
    );

    harness
        .prompt("should stay guarded while key is cooling")
        .await;
    harness.wait_for_event("session.execution.failed").await;

    assert_eq!(
        harness.model.calls(),
        0,
        "an all-cooling pool must NEVER dispatch an unauthenticated api_key=None request"
    );
    let failed = harness.sink.data("session.execution.failed");
    assert_eq!(failed.len(), 1);
    let err_msg = failed[0]["error"]["message"].as_str().unwrap_or_default();
    assert!(
        err_msg.contains("cooling down") && err_msg.contains("rate_limit"),
        "expected rate_limit cooldown message, got: {err_msg:?}"
    );
}

#[tokio::test]
async fn model_unavailable_records_model_health_without_poisoning_key_pool() {
    let harness = Harness::new(
        vec![Script::Failure {
            kind: escape_llm::FailureKind::ModelUnavailable,
            message: "model retired or disabled".to_owned(),
        }],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-healthy", true).await;

    harness.prompt("trigger model_unavailable").await;
    harness.wait_for_event("session.execution.failed").await;

    let now = escape_types::now_millis();
    assert!(
        !harness
            .runtime
            .model_health()
            .is_available("test/alpha", now),
        "ModelUnavailable failure must mark test/alpha cooling in ModelHealth"
    );
    assert!(
        !harness
            .runtime
            .key_pool()
            .is_cooling("test", Some("cred_primary"), now),
        "ModelUnavailable must not poison the provider credential in KeyPool"
    );
}
