//! Compaction model policy: no automatic fallback on quota/auth failures and
//! fallback-free turn-model selection when no chain is configured.

use std::sync::Arc;

use serde_json::{Value, json};

use crate::support::*;

/// Waits until the inbox row is consumed and every compaction row settled,
/// returning the compaction rows.
async fn wait_compaction(harness: &Harness) -> Vec<Value> {
    let deadline = std::time::Instant::now() + EVENT_WAIT;
    loop {
        let rows = compaction_rows(harness).await;
        let settled = rows.iter().all(|row| {
            matches!(
                row.get("status").and_then(Value::as_str),
                Some("completed" | "failed")
            )
        });
        if settled && harness.inbox().await.is_empty() && !rows.is_empty() {
            return rows;
        }
        let inbox = harness.inbox().await;
        assert!(
            std::time::Instant::now() < deadline,
            "timed out after {EVENT_WAIT:?} waiting for a settled compaction row and an \
             empty inbox; saw {} row(s) {rows:?} and {} inbox row(s) {inbox:?}",
            rows.len(),
            inbox.len()
        );
        tokio::time::sleep(POLL).await;
    }
}

async fn compaction_rows(harness: &Harness) -> Vec<Value> {
    harness
        .messages()
        .await
        .into_iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
        .collect()
}

/// Enqueues the same `compaction` inbox row `POST /api/session/:sid/compact`
/// writes and wakes the actor.
async fn enqueue_compaction(harness: &Harness) {
    harness
        .store
        .enqueue(escape_store::NewInbox {
            id: escape_types::MessageId::new().into_inner(),
            session_id: harness.session.clone(),
            kind: "compaction".to_owned(),
            payload: json!({
                "time": {"created": escape_types::now_millis()},
                "status": "pending",
                "reason": "manual"
            }),
            delivery: escape_store::Delivery::Queue,
        })
        .await
        .expect("compaction enqueued");
    harness
        .runtime
        .notify(&harness.session)
        .await
        .expect("notify");
}

/// No automatic compaction fallback: a failure on the first compaction
/// candidate fails compaction without trying a second model.
#[tokio::test]
async fn compaction_does_not_fallback_on_quota() {
    let harness = Harness::new(
        vec![Script::Failure {
            kind: escape_llm::FailureKind::Quota,
            message: "Resource has been exhausted (e.g. check quota).".to_owned(),
        }],
        Arc::new(AllowAll),
        json!({"models": {"chains": {"compaction": ["test/alpha", "test/beta"]}}}),
        None,
    )
    .await;
    enqueue_compaction(&harness).await;
    let rows = wait_compaction(&harness).await;

    assert_eq!(rows.len(), 1, "exactly one compaction row: {rows:?}");
    assert_eq!(rows[0]["status"], "failed");
    assert_eq!(
        harness.model.calls(),
        1,
        "no fallback candidate attempted in compaction"
    );
    assert!(!harness.sink.has("session.model.fallback"));
    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session row")
        .expect("session exists");
    assert_eq!(
        session["model"]["id"], "alpha",
        "compaction never rewrites the session's configured model: {session}"
    );
}

/// `Auth` says the *key* is wrong, not that the model is unusable: compaction
/// makes exactly one attempt and surfaces the typed error.
#[tokio::test]
async fn compaction_does_not_advance_on_auth() {
    let harness = Harness::new(
        vec![Script::Failure {
            kind: escape_llm::FailureKind::Auth,
            message: "invalid api key".to_owned(),
        }],
        Arc::new(AllowAll),
        json!({"models": {"chains": {"compaction": ["test/alpha", "test/beta"]}}}),
        None,
    )
    .await;
    enqueue_compaction(&harness).await;
    let rows = wait_compaction(&harness).await;

    assert_eq!(rows.len(), 1, "exactly one compaction row: {rows:?}");
    assert_eq!(rows[0]["status"], "failed");
    assert_eq!(
        rows[0]["error"]["message"], "invalid api key",
        "the provider text is preserved: {rows:?}"
    );
    assert_eq!(
        harness.model.calls(),
        1,
        "an auth failure must not spend a second candidate"
    );
    assert!(harness.inbox().await.is_empty(), "the row is consumed");
}

/// No `models.chains.compaction` and no `models.chain`: compaction runs on
/// exactly the model the session already uses, as it always did.
#[tokio::test]
async fn compaction_without_a_chain_uses_the_turn_model() {
    let harness = Harness::new(
        vec![text_script("## Objective\nsummarized on the turn model")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    enqueue_compaction(&harness).await;
    let rows = wait_compaction(&harness).await;

    assert_eq!(rows.len(), 1, "exactly one compaction row: {rows:?}");
    assert_eq!(rows[0]["status"], "completed");
    assert_eq!(
        rows[0]["model"]["id"], "alpha",
        "without a chain the turn model produces the summary"
    );
    assert_eq!(harness.model.calls(), 1);
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].model.model.model_id, "alpha",
        "the request went to the turn model"
    );
    // The row commits before its event is published, so the sink is awaited
    // rather than read the instant the row appears.
    harness.wait_for_events("session.compaction.ended", 1).await;
    let ended = harness.sink.data("session.compaction.ended");
    assert_eq!(
        ended.len(),
        1,
        "one ended event per compaction run: {ended:?}"
    );
    assert_eq!(ended[0]["model"]["id"], "alpha");
}

/// A configured chain entry whose provider declares credential env names but
/// has no stored or environment credential is skipped without spending the
/// single attempt, so a stale `models.chain` preference cannot wedge compaction
/// on an unconnected provider while the session's own model works.
#[tokio::test]
async fn compaction_skips_an_unconnected_provider_and_uses_the_turn_model() {
    let harness = Harness::new(
        vec![text_script("## Objective\nsummarized on the turn model")],
        Arc::new(AllowAll),
        json!({"models": {"chains": {"compaction": ["other/gamma", "test/alpha"]}}}),
        None,
    )
    .await;
    enqueue_compaction(&harness).await;
    let rows = wait_compaction(&harness).await;

    assert_eq!(rows.len(), 1, "exactly one compaction row: {rows:?}");
    assert_eq!(rows[0]["status"], "completed");
    assert_eq!(
        rows[0]["model"]["id"], "alpha",
        "the unconnected provider was skipped and the turn model summarized: {rows:?}"
    );
    assert_eq!(harness.model.calls(), 1);
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].model.model.model_id, "alpha",
        "the request went to the turn model, not the unconnected provider"
    );
}
