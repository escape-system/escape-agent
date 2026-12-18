//! Turn-loop fail-loud policy: no model fallback on provider failures, same-model
//! key rotation and transient retries.

use std::sync::Arc;

use escape_store::NewCredential;
use serde_json::{Value, json};

use crate::support::*;

/// (c) A non-retryable failure class never advances the chain.
///
/// `auth` fails identically on every model, so switching would burn a request to
/// learn nothing. `FallbackPolicy::allows` requires `kind.is_retryable()`, and
/// this is the regression that keeps that guard honest: the chain is configured
/// and runnable, so a fallback *would* happen if the class were retryable.
#[tokio::test]
async fn auth_failure_does_not_advance_the_chain() {
    let harness = Harness::new(
        vec![Script::Failure {
            kind: escape_llm::FailureKind::Auth,
            message: "invalid api key".to_owned(),
        }],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/beta"]}}),
        None,
    )
    .await;
    harness.prompt("hi").await;
    harness.wait_for_event("session.execution.failed").await;

    assert_eq!(
        harness.sink.count("session.model.fallback"),
        0,
        "an auth failure must not switch models: {:?}",
        harness.sink.kinds()
    );
    assert_eq!(
        harness.model.calls(),
        1,
        "no second attempt was made for a permanent failure"
    );
    assert_eq!(
        harness.model.requests()[0].model.model.model_id,
        "alpha",
        "the turn stayed on the session model"
    );
}

/// (c) The same guard with a two-key pool: `auth` rotates the key but never the
/// model, so both keys are tried on the session model and the chain is still
/// never advanced.
///
/// This is the case that separates the two rotation axes: exhausting the pool is
/// what makes a *retryable* class advance the chain (`key_pool`'s
/// `all_keys_exhausted_advances_the_chain_once`), while a permanent class stays
/// put no matter how many keys it consumed.
#[tokio::test]
async fn auth_failure_on_two_keys_does_not_advance_the_chain() {
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: escape_llm::FailureKind::Auth,
                message: "invalid api key (primary)".to_owned(),
            },
            Script::Failure {
                kind: escape_llm::FailureKind::Auth,
                message: "invalid api key (backup)".to_owned(),
            },
        ],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/beta"]}}),
        None,
    )
    .await;
    // First credential of an integration activates; the second keeps the
    // selection, so the pool is exactly [primary, backup].
    for (id, secret, active) in [
        ("cred_primary", "sk-primary", true),
        ("cred_backup", "sk-backup", false),
    ] {
        harness
            .store
            .create_credential(NewCredential {
                id: Some(id.to_owned()),
                integration_id: "test".to_owned(),
                label: None,
                value: json!({"type": "key", "key": secret}),
                active: Some(active),
            })
            .await
            .expect("credential");
    }

    harness.prompt("hi").await;
    harness.wait_for_event("session.execution.failed").await;

    // One attempt per key, both on the session model: the pool was exhausted
    // before the chain was ever consulted.
    assert_eq!(
        harness.model.calls(),
        2,
        "one attempt per usable key, no more"
    );
    let requests = harness.model.requests();
    assert_eq!(requests[0].options.api_key.as_deref(), Some("sk-primary"));
    assert_eq!(requests[1].options.api_key.as_deref(), Some("sk-backup"));
    assert_eq!(requests[0].model.model.model_id, "alpha");
    assert_eq!(requests[1].model.model.model_id, "alpha");
    assert_eq!(
        harness.sink.count("session.model.fallback"),
        0,
        "a permanent class never switches models, even across keys: {:?}",
        harness.sink.kinds()
    );
    assert!(
        harness
            .model
            .requests()
            .iter()
            .all(|request| request.model.model.model_id != "beta"),
        "the configured chain entry was never requested"
    );

    // The turn still fails as one row: rotation rewrites the same assistant row
    // instead of leaving a second one behind.
    let messages = harness.messages().await;
    let rows = assistants(&messages);
    assert_eq!(rows.len(), 1, "one failed assistant row: {rows:?}");
    assert!(rows[0].get("error").is_some(), "{}", rows[0]);
    assert_ne!(rows[0]["finish"], "stop", "{}", rows[0]);
}

/// Helper asserting a provider failure never switches models mid-turn regardless
/// of `models.chain` / `models.fallback`.
async fn assert_turn_fails_without_fallback(
    kind: escape_llm::FailureKind,
    message: &str,
    models_cfg: Value,
) {
    let expected_attempts = match kind {
        escape_llm::FailureKind::Transport | escape_llm::FailureKind::EmptyResponse => 3,
        _ => 1,
    };
    let scripts = (0..expected_attempts)
        .map(|_| Script::Failure {
            kind,
            message: message.to_owned(),
        })
        .collect();
    let harness = Harness::new(
        scripts,
        Arc::new(AllowAll),
        json!({ "models": models_cfg }),
        None,
    )
    .await;
    harness.prompt("hi").await;
    harness.wait_for_event("session.execution.failed").await;

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        expected_attempts,
        "only bounded same-model attempts are tried: {requests:?}"
    );
    assert!(
        requests
            .iter()
            .all(|request| request.model.model.model_id == "alpha"),
        "every attempt stayed on chosen model alpha without chain fallback: {requests:?}"
    );
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
    assert!(!harness.sink.has("session.execution.succeeded"));

    let failures = harness.sink.data("session.execution.failed");
    assert_eq!(failures.len(), 1);
    assert_eq!(failures[0]["error"]["type"], "ProviderError");
    let err_msg = failures[0]["error"]["message"].as_str().unwrap_or("");
    assert!(err_msg.contains(message), "{err_msg}");

    let messages = harness.messages().await;
    let rows = assistants(&messages);
    assert_eq!(rows.len(), 1, "{messages:?}");
    assert!(rows[0].get("error").is_some(), "{}", rows[0]);
    assert_ne!(rows[0]["finish"], "stop");
}

#[tokio::test]
async fn empty_response_does_not_fallback_to_chain() {
    assert_turn_fails_without_fallback(
        escape_llm::FailureKind::EmptyResponse,
        "alpha returned no output",
        json!({
            "chain": ["test/alpha", "test/beta"],
            "fallback": {"on": ["empty_response"], "max_hops": 2}
        }),
    )
    .await;
}

#[tokio::test]
async fn transport_failure_does_not_fallback_to_chain() {
    assert_turn_fails_without_fallback(
        escape_llm::FailureKind::Transport,
        "alpha transport boom",
        json!({
            "chain": ["test/beta", "test/gamma"],
            "fallback": {"on": ["transport"], "max_hops": 2}
        }),
    )
    .await;
}

#[tokio::test]
async fn quota_failure_does_not_fallback_to_chain() {
    assert_turn_fails_without_fallback(
        escape_llm::FailureKind::Quota,
        "Resource has been exhausted (e.g. check quota).",
        json!({
            "chain": ["test/alpha", "test/beta"],
            "fallback": {"on": ["empty_response", "transport", "quota"], "max_hops": 2}
        }),
    )
    .await;
}

#[tokio::test]
async fn rate_limit_failure_does_not_fallback_to_chain() {
    assert_turn_fails_without_fallback(
        escape_llm::FailureKind::RateLimit,
        "429 Too Many Requests: rate limit reached",
        json!({
            "chain": ["test/alpha", "test/beta"],
            "fallback": {"on": ["rate_limit"], "max_hops": 2}
        }),
    )
    .await;
}

#[tokio::test]
async fn transport_stream_closed_recovers_on_retry_within_same_model() {
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: escape_llm::FailureKind::Transport,
                message: "provider stream closed before completion".to_owned(),
            },
            text_script("recovered after drop"),
        ],
        Arc::new(AllowAll),
        json!({ "models": { "chain": ["test/alpha", "test/beta"] } }),
        None,
    )
    .await;
    harness.prompt("hi").await;
    harness.wait_for_event("session.execution.succeeded").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2, "retried once on transient drop");
    assert!(
        requests
            .iter()
            .all(|request| request.model.model.model_id == "alpha"),
        "retry stayed on chosen model alpha: {requests:?}"
    );
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
}
