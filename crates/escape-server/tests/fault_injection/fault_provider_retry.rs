//! Scenario 3: provider 429/503 handling. In-step same-model multi-key
//! rotation, durable same-model retry with explicit `Retry-After` honored,
//! restart during backoff with remaining attempts preserved, and no model
//! fallback events or duplicate schedules/jobs.

use std::sync::Arc;

use escape_llm::FailureKind;
use escape_store::{NewCredential, SessionPatch};
use serde_json::json;

use crate::jobs_support::{
    PersistingWakeEvents, TestClock, live_retry_jobs, make_service, restore_service, retry_metadata,
};
use crate::runtime_harness::{RuntimeHarness, assistants, has_assistant_text};
use crate::support::*;

async fn seed_key(harness: &RuntimeHarness, id: &str, secret: &str, active: bool) {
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

#[tokio::test]
async fn in_step_multi_key_rotation_stays_on_same_model() {
    let harness = RuntimeHarness::plain(
        vec![
            Script::Failure {
                kind: FailureKind::RateLimit,
                message: "HTTP 429 Too Many Requests".to_owned(),
            },
            text_script("served by the backup key"),
        ],
        json!({"models": {"chain": ["test/alpha", "test/beta"]}}),
    )
    .await;
    seed_key(&harness, "cred_primary", "sk-primary", true).await;
    seed_key(&harness, "cred_backup", "sk-backup", false).await;

    harness.prompt("hi").await;
    assert!(harness.sink.has("session.execution.succeeded"));
    assert_eq!(harness.model.calls(), 2, "one attempt per healthy key");
    let requests = harness.model.requests();
    assert_eq!(requests[0].options.api_key.as_deref(), Some("sk-primary"));
    assert_eq!(requests[1].options.api_key.as_deref(), Some("sk-backup"));
    for request in &requests {
        assert_eq!(request.model.model.model_id, "alpha");
        assert_eq!(request.model.model.provider_id, "test");
    }
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
    assert_eq!(assistants(&harness.messages().await).len(), 1);
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn retry_after_durable_retry_survives_restart_and_resumes_same_model() {
    let harness = RuntimeHarness::plain(
        vec![
            Script::Http {
                status: 429,
                message: "Too Many Requests".to_owned(),
                retry_after_ms: Some(120_000),
            },
            text_script("recovered after restart"),
        ],
        json!({}),
    )
    .await;
    seed_key(&harness, "cred_explicit", "sk-explicit", true).await;
    harness
        .store
        .patch_session(
            &harness.session,
            SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_explicit"
                })),
                ..SessionPatch::default()
            },
        )
        .await
        .expect("patch model");

    let clock = TestClock::new(1_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let service = make_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart_with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start");
    harness.enqueue("do work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, crate::runtime_harness::EVENT_WAIT)
        .await
        .expect("turn settles on durable retry");

    let jobs = service.jobs(None, true).await;
    let live = live_retry_jobs(&jobs);
    assert_eq!(live.len(), 1, "exactly one scheduled retry: {jobs:?}");
    let job = live[0].clone();
    let retry = retry_metadata(&job);
    assert_eq!(retry["attempt"], json!(1));
    assert_eq!(retry["maxAttempts"], json!(4));
    assert_eq!(retry["delayMs"], json!(120_000), "Retry-After honored");
    assert_eq!(retry["error"]["status"], json!(429));
    assert_eq!(retry["error"]["retryAfterMs"], json!(120_000));
    assert_eq!(retry["model"]["id"], json!("alpha"));
    let scheduled = harness.sink.data("session.retry.scheduled");
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["attempt"], json!(1));
    assert_eq!(scheduled[0]["at"], json!(retry["atMs"]));
    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("mission query")
        .expect("active mission");
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 20)
        .await
        .expect("deliveries");
    assert_eq!(deliveries.len(), 1, "one idempotency claim: {deliveries:?}");
    assert_eq!(
        deliveries[0].idempotency_key,
        retry["idempotencyKey"].as_str().unwrap_or_default()
    );

    // Restart during the Retry-After backoff window.
    let events2 = Arc::new(PersistingWakeEvents::default());
    let restored = restore_service(
        Arc::clone(&harness.store),
        Arc::clone(&events2),
        Arc::clone(&clock),
    )
    .await;
    let runtime2 = harness.restart_with_jobs(Arc::clone(&restored));
    events2.attach(&harness.store, &runtime2);
    runtime2.start().await.expect("restored start");
    let jobs2 = restored.jobs(None, true).await;
    let live2 = live_retry_jobs(&jobs2);
    assert_eq!(live2.len(), 1, "no duplicate retry job: {jobs2:?}");
    assert_eq!(live2[0].id, job.id);
    assert_eq!(retry_metadata(live2[0])["attempt"], json!(1));
    assert_eq!(
        retry_metadata(live2[0])["atMs"],
        retry["atMs"],
        "remaining backoff deadline preserved"
    );
    let deliveries_after = harness
        .store
        .list_deliveries(&mission.id, 20)
        .await
        .expect("deliveries");
    assert_eq!(deliveries_after.len(), 1, "no duplicate delivery claim");
    let snapshot = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert_eq!(snapshot.retries.len(), 1, "{:?}", snapshot.retries);
    assert_eq!(snapshot.retries[0].attempt, 1);

    clock.advance(120_000);
    assert_eq!(restored.tick_due().await, 1, "restored retry fires once");
    wait_for("resumed assistant answer", || async {
        has_assistant_text(&harness, "recovered after restart").await
    })
    .await;
    runtime2
        .wait_idle(&harness.session, crate::runtime_harness::EVENT_WAIT)
        .await
        .expect("resumed turn settles");

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2, "one failed call plus one resumed call");
    for request in &requests {
        assert_eq!(request.model.model.model_id, "alpha");
        assert_eq!(request.model.model.provider_id, "test");
        assert_eq!(request.options.api_key.as_deref(), Some("sk-explicit"));
    }
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
    assert_eq!(harness.sink.count("session.retry.scheduled"), 1);
    assert!(request_contains(&requests[1], "[Auto-Retry #1/4]"));
    let after = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert!(
        after.retries.is_empty(),
        "success clears retry: {:?}",
        after.retries
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn service_unavailable_503_schedules_durable_retry_without_fallback() {
    let failure = || Script::Http {
        status: 503,
        message: "Service Unavailable".to_owned(),
        retry_after_ms: None,
    };
    let harness = RuntimeHarness::plain(
        vec![failure(), failure(), failure()],
        json!({"models": {"chain": ["test/alpha", "test/beta"]}}),
    )
    .await;
    let clock = TestClock::new(2_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let service = make_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart_with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start");
    harness.enqueue("do work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, crate::runtime_harness::EVENT_WAIT)
        .await
        .expect("turn settles after bounded in-step transport retries");

    assert_eq!(
        harness.model.calls(),
        3,
        "bounded in-step transport attempts"
    );
    for request in harness.model.requests() {
        assert_eq!(request.model.model.model_id, "alpha");
    }
    let jobs = service.jobs(None, true).await;
    let live = live_retry_jobs(&jobs);
    assert_eq!(live.len(), 1, "one durable retry after 503: {jobs:?}");
    let retry = retry_metadata(live[0]);
    assert_eq!(retry["attempt"], json!(1));
    assert_eq!(retry["maxAttempts"], json!(4));
    assert_eq!(
        retry["delayMs"],
        json!(10_000),
        "default 503 backoff preserved"
    );
    assert_eq!(retry["model"]["id"], json!("alpha"));
    let scheduled = harness.sink.data("session.retry.scheduled");
    assert_eq!(scheduled.len(), 1);
    let message = scheduled[0]["error"]["message"]
        .as_str()
        .unwrap_or_default();
    assert!(
        message.contains("503") || message.contains("Service Unavailable"),
        "{message}"
    );
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
}
