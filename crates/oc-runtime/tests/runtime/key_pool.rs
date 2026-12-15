//! Credential rotation inside one turn step: one model candidate, many keys.
//!
//! Every test seeds stored credentials only. `std::env::set_var` is deliberately
//! unused: the tests of this binary run in parallel, so a process-global
//! environment mutation would race the provider environment fallback.

use std::sync::Arc;

use oc_store::NewCredential;
use serde_json::json;

use crate::support::*;

/// Store one key for the `test` integration.
///
/// The first credential of an integration becomes active; `active: Some(false)`
/// keeps the current selection, so seeding `primary` then `backup` yields exactly
/// one active row and a two-row pool ordered primary-first.
async fn seed_key(harness: &Harness, id: &str, secret: &str, active: bool) {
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

/// A pre-stream `quota` failure: the class a spent key reports.
fn quota_failure() -> Script {
    Script::Failure {
        kind: oc_llm::FailureKind::Quota,
        message: "quota exhausted for this key".to_owned(),
    }
}

fn auth_failure() -> Script {
    Script::Failure {
        kind: oc_llm::FailureKind::Auth,
        message: "invalid api key".to_owned(),
    }
}

/// The backup key serves the same model in the same step: two provider calls,
/// one assistant row, zero fallback events, and the durable primary moved.
#[tokio::test]
async fn quota_on_the_active_key_rotates_to_the_backup_key() {
    let harness = Harness::new(
        vec![quota_failure(), text_script("served by the backup key")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-primary", true).await;
    seed_key(&harness, "cred_backup", "sk-backup", false).await;

    harness.prompt("hi").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "events={:?} calls={} inbox={:?} msgs={:?}",
        harness.sink.kinds(),
        harness.model.calls(),
        harness.inbox().await,
        harness.messages().await
    );
    assert_eq!(harness.model.calls(), 2, "one attempt per usable key");

    let requests = harness.model.requests();
    assert_eq!(requests[0].options.api_key.as_deref(), Some("sk-primary"));
    assert_eq!(requests[1].options.api_key.as_deref(), Some("sk-backup"));
    assert_eq!(requests[0].model.model.model_id, "alpha");
    assert_eq!(requests[1].model.model.model_id, "alpha");
    assert_eq!(
        harness.sink.count("session.model.fallback"),
        0,
        "a key rotation never announces a model switch: {:?}",
        harness.sink.kinds()
    );

    let messages = harness.messages().await;
    let rows = assistants(&messages);
    assert_eq!(
        rows.len(),
        1,
        "the rotated attempt reuses the assistant row: {rows:?}"
    );
    assert_eq!(rows[0]["finish"], "stop", "{:?}", rows[0]);

    // The dead key lost the durable primary flag, so a restart does not pick it
    // first.
    let ids: Vec<String> = harness
        .store
        .credential_pool("test")
        .await
        .expect("pool")
        .into_iter()
        .map(|row| row.id)
        .collect();
    assert_eq!(
        ids,
        vec!["cred_backup".to_owned(), "cred_primary".to_owned()],
        "the primary pointer moved to the healthy key"
    );
}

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

/// `auth` rotates the key but never the model: a revoked key says nothing about
/// the next key.
#[tokio::test]
async fn auth_failure_rotates_without_chain_advance() {
    let harness = Harness::new(
        vec![auth_failure(), text_script("the backup key is valid")],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/beta"]}}),
        None,
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-revoked", true).await;
    seed_key(&harness, "cred_backup", "sk-valid", false).await;

    harness.prompt("hi").await;

    assert!(
        harness.sink.has("session.execution.succeeded"),
        "events={:?} calls={} inbox={:?} msgs={:?}",
        harness.sink.kinds(),
        harness.model.calls(),
        harness.inbox().await,
        harness.messages().await
    );
    assert_eq!(harness.model.calls(), 2, "the revoked key was retried once");
    assert_eq!(
        harness.sink.count("session.model.fallback"),
        0,
        "an auth failure must not switch models: {:?}",
        harness.sink.kinds()
    );
    let requests = harness.model.requests();
    assert_eq!(requests[0].model.model.model_id, "alpha");
    assert_eq!(requests[1].model.model.model_id, "alpha");
}

/// Rotation rebuilds only the credential: both requests carry the identical
/// model reference.
#[tokio::test]
async fn rotate_uses_the_same_model_reference() {
    let harness = Harness::new(
        vec![quota_failure(), text_script("same model, next key")],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/beta"]}}),
        None,
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-primary", true).await;
    seed_key(&harness, "cred_backup", "sk-backup", false).await;

    harness.prompt("hi").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2, "two keys, one model candidate");
    assert_eq!(
        requests[0].model.model.model_id, requests[1].model.model.model_id,
        "rotation must not change the model id"
    );
    assert_eq!(
        requests[0].model.model.provider_id, requests[1].model.model.provider_id,
        "rotation stays on the same provider"
    );
    assert_eq!(
        requests[0].model.variant.is_some(),
        requests[1].model.variant.is_some(),
        "rotation keeps the same variant selection"
    );
    assert_eq!(requests[1].model.model.model_id, "alpha");
}

#[tokio::test]
async fn explicit_credential_id_routes_selected_key_first_with_backup_rotation() {
    let harness = Harness::new(
        vec![quota_failure(), text_script("rotated to primary backup")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-primary", true).await;
    seed_key(&harness, "cred_second", "sk-second", false).await;

    harness
        .store
        .patch_session(
            &harness.session,
            oc_store::SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_second"
                })),
                ..oc_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch session model with credentialID");

    harness.prompt("use key 2").await;
    assert!(harness.sink.has("session.execution.succeeded"));
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].options.api_key.as_deref(), Some("sk-second"));
    assert_eq!(
        requests[0].options.credential_id.as_deref(),
        Some("cred_second")
    );
    assert_eq!(requests[1].options.api_key.as_deref(), Some("sk-primary"));
}

#[tokio::test]
async fn stream_closed_before_completion_rotates_and_retries_single_key() {
    let eof_event = oc_llm::LlmEvent::ProviderError {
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
            Script::Events(vec![oc_llm::LlmEvent::ProviderError {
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
        oc_llm::FailureKind::RateLimit,
        oc_types::now_millis(),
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

/// Regression: a transient failure on a single-key provider recovers within
/// bounded retries and leaves the sole key healthy (not cooling) for the
/// following step or concurrent workers.
#[tokio::test]
async fn single_key_transient_rate_limit_recovers_without_poisoning_next_step() {
    let eof_event = oc_llm::LlmEvent::ProviderError {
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
        !harness
            .runtime
            .key_pool()
            .is_cooling("test", Some("cred_only"), oc_types::now_millis()),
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

#[tokio::test]
async fn model_unavailable_records_model_health_without_poisoning_key_pool() {
    let harness = Harness::new(
        vec![Script::Failure {
            kind: oc_llm::FailureKind::ModelUnavailable,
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

    let now = oc_types::now_millis();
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

#[tokio::test]
async fn key_health_includes_harness_turn_hook_pool_health() {
    struct MockAcpHook;

    #[async_trait::async_trait]
    impl oc_runtime::HarnessTurnHook for MockAcpHook {
        fn handles(&self, _model: &oc_types::ModelRef) -> bool {
            false
        }

        fn pool_health(&self, _now_ms: i64) -> Vec<oc_tools::key_health::KeyHealthProvider> {
            vec![oc_tools::key_health::KeyHealthProvider {
                provider_id: "antigravity-acp".to_owned(),
                keys: vec![oc_tools::key_health::KeyHealthKey {
                    credential_id: Some("work".to_owned()),
                    label: Some("work@example.com".to_owned()),
                    active: true,
                    limited: false,
                    cooldown_until_ms: None,
                    kind: None,
                    failures: None,
                    source: Some("acp_profile".to_owned()),
                }],
            }]
        }

        async fn run_turn(
            &self,
            _request: oc_runtime::HarnessTurnRequest,
            _cancel: oc_runtime::HarnessCancelToken,
            _events: tokio::sync::mpsc::UnboundedSender<oc_runtime::HarnessStreamEvent>,
        ) -> oc_runtime::HarnessTurnOutcome {
            unreachable!("handles returns false")
        }
    }

    let harness = Harness::new(
        vec![
            named_tool_script(
                "key_health",
                "call_kh_acp",
                json!({"include_models": false}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_harness_turn(Arc::new(MockAcpHook));
    runtime.start().await.expect("start");
    harness.enqueue("inspect key_health").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    let kh_text = request_tool_result(&requests[1], 0);
    let kh_json: serde_json::Value = serde_json::from_str(&kh_text).expect("json key_health");
    let providers = kh_json["providers"].as_array().expect("providers array");
    let acp = providers
        .iter()
        .find(|p| p["providerID"] == "antigravity-acp")
        .expect("antigravity-acp provider must appear in key_health");
    assert_eq!(acp["keys"][0]["credentialID"], "work");
    assert_eq!(acp["keys"][0]["source"], "acp_profile");
    assert_eq!(acp["keys"][0]["active"], true);
}
