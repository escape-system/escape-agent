//! Same-model key rotation: quota, auth and explicit `credentialID` selection.

use std::sync::Arc;

use serde_json::json;

use super::helpers::{auth_failure, quota_failure, seed_key};
use crate::support::*;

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
            escape_store::SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_second"
                })),
                ..escape_store::SessionPatch::default()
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
