//! Durable same-model provider retry across restarts (`docs/34` §5.4.3).
//!
//! A transient `429`/`503` failure schedules a delayed `runtime:auto_retry`
//! `JobKind::Prompt` job whose retry state (attempt, timing, error, model and
//! idempotency key) is durably persisted. Restarting mid-backoff restores the
//! same job and pending-retry state, keeps the same resolved model and explicit
//! credential, and never duplicates schedules or jobs.

use std::sync::Arc;

use escape_jobs::{JobRecord, JobState};
use escape_store::{NewCredential, NewMessage, SessionPatch};
use serde_json::json;

use super::durable_retry_support::*;
use crate::mission_recovery_helpers::{TestClock, wait_for};
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn restart_mid_backoff_resumes_same_model_without_duplicate() {
    let harness = Harness::new(
        vec![rate_limit_429(), text_script("recovered after restart")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    // Keep an explicit model + credential selection on the session.
    harness
        .store
        .create_credential(NewCredential {
            id: Some("cred_explicit".to_owned()),
            integration_id: "test".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "sk-explicit"}),
            active: Some(true),
        })
        .await
        .expect("credential");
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
        .expect("patch explicit model/key");

    let clock = TestClock::new(1_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let service = make_persisting_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);

    harness.enqueue("do work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("turn settles on retry");

    let jobs = service.jobs(None, true).await;
    let live = live_retry_jobs(&jobs);
    assert_eq!(live.len(), 1, "exactly one scheduled retry: {jobs:?}");
    let job = live[0].clone();
    assert!(
        matches!(job.state, JobState::Scheduled { .. }),
        "{:?}",
        job.state
    );
    let retry = retry_metadata(&job);
    assert_eq!(retry["attempt"], json!(1));
    assert_eq!(retry["maxAttempts"], json!(4));
    assert_eq!(retry["delayMs"], json!(10_000));
    assert_eq!(
        retry["atMs"].as_i64().expect("atMs") - retry["scheduledAt"].as_i64().expect("scheduledAt"),
        10_000
    );
    assert_eq!(retry["sessionID"], json!(harness.session));
    assert_eq!(retry["error"]["status"], json!(429));
    assert_eq!(retry["model"]["providerID"], json!("test"));
    assert_eq!(retry["model"]["id"], json!("alpha"));
    assert_eq!(retry["model"]["credentialID"], json!("cred_explicit"));

    let mission = runtime
        .active_mission(&harness.session)
        .await
        .expect("mission query")
        .expect("active mission");
    let key = retry["idempotencyKey"].as_str().expect("idempotency key");
    assert!(
        key.starts_with(&format!("retry:{}:1:", harness.session)),
        "{key}"
    );
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 20)
        .await
        .expect("deliveries");
    assert_eq!(deliveries.len(), 1, "one delivery claim: {deliveries:?}");
    assert_eq!(deliveries[0].idempotency_key, key);
    assert_eq!(
        deliveries[0].ref_id,
        retry["assistantMessageID"].as_str().expect("assistant id")
    );

    // The runtime persists the retry job snapshot synchronously, independent of
    // the host event bridge, so a kill -9 during backoff cannot lose it.
    let stored = harness.store.jobs_all().await.expect("stored jobs");
    let stored_row = stored
        .into_iter()
        .find(|value| value["id"] == json!(job.id))
        .expect("retry job row persisted");
    let stored_record: JobRecord = serde_json::from_value(stored_row).expect("job record");
    assert!(matches!(stored_record.state, JobState::Scheduled { .. }));
    assert_eq!(
        stored_record.metadata.as_ref().expect("meta")["retry"]["attempt"],
        json!(1)
    );

    assert_eq!(harness.model.calls(), 1);
    let first_request = harness.model.requests()[0].clone();
    assert_eq!(first_request.model.model.model_id, "alpha");
    assert_eq!(
        first_request.options.api_key.as_deref(),
        Some("sk-explicit")
    );

    // Kill -9 during backoff: restore the job service from SQLite and start a
    // fresh runtime over the same store.
    let events2 = Arc::new(PersistingWakeEvents::default());
    let restored = restore_persisting_service(
        Arc::clone(&harness.store),
        Arc::clone(&events2),
        Arc::clone(&clock),
    )
    .await;
    let runtime2 = harness.restart().with_jobs(Arc::clone(&restored));
    events2.attach(&harness.store, &runtime2);
    runtime2.start().await.expect("restored runtime starts");

    let jobs2 = restored.jobs(None, true).await;
    let live2 = live_retry_jobs(&jobs2);
    assert_eq!(live2.len(), 1, "no duplicate retry job: {jobs2:?}");
    assert_eq!(live2[0].id, job.id);
    let deliveries_after = harness
        .store
        .list_deliveries(&mission.id, 20)
        .await
        .expect("deliveries");
    assert_eq!(
        deliveries_after.len(),
        1,
        "no duplicate delivery claim: {deliveries_after:?}"
    );

    let snapshot = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert_eq!(snapshot.retries.len(), 1, "{:?}", snapshot.retries);
    assert_eq!(snapshot.retries[0].session_id, harness.session);
    assert_eq!(snapshot.retries[0].attempt, 1);
    assert_eq!(
        snapshot.retries[0].at_ms,
        retry["atMs"].as_i64().expect("atMs")
    );
    assert!(snapshot.busy_sessions.contains(&harness.session));
    assert!(runtime2.is_tree_busy(&harness.session).await);

    // Remaining backoff fires the restored job exactly once.
    clock.advance(10_000);
    assert_eq!(restored.tick_due().await, 1, "restored retry fires once");
    wait_for("resumed assistant answer", || async {
        has_assistant_text(&harness, "recovered after restart").await
    })
    .await;
    runtime2
        .wait_idle(&harness.session, IDLE_WAIT)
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
    assert!(
        request_contains(&requests[1], "[Auto-Retry #1/4]"),
        "resumed prompt reaches the model"
    );
    let after = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert!(
        after.retries.is_empty(),
        "success clears retry: {:?}",
        after.retries
    );
}

#[tokio::test]
async fn consumed_restored_retry_job_is_cleaned_up_without_rehydration() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let clock = TestClock::new(9_000_000);
    let stale = stored_retry_job(StoredRetryJob {
        id: "job_42",
        session: &harness.session,
        cwd: &harness.work,
        queued_ms: 8_999_000,
        run_at_ms: 9_999_000,
        attempt: 2,
        metadata: Some(json!({
            "retry": {
                "attempt": 2,
                "atMs": 9_999_000,
                "message": "HTTP 429 Too Many Requests"
            }
        })),
    });
    harness
        .store
        .save_job(&serde_json::to_value(&stale).expect("stale job json"))
        .await
        .expect("save stale retry job");
    harness
        .store
        .append_message(NewMessage {
            id: "msg_job_42_1".to_owned(),
            session_id: harness.session.clone(),
            kind: "synthetic".to_owned(),
            data: json!({"text": "already delivered wakeup"}),
            time_created: 8_999_500,
        })
        .await
        .expect("synthetic wakeup message exists");

    let events = Arc::new(PersistingWakeEvents::default());
    let restored =
        restore_persisting_service(Arc::clone(&harness.store), Arc::clone(&events), clock).await;
    let runtime = harness.restart().with_jobs(Arc::clone(&restored));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("restored start");

    let job = restored.job("job_42").await.expect("restored stale job");
    assert!(
        matches!(job.state, JobState::Cancelled),
        "consumed restored retry job is cancelled: {:?}",
        job.state
    );
    let snapshot = runtime.tree_runtime_snapshot(&harness.session).await;
    assert!(
        snapshot.retries.is_empty(),
        "consumed job never rehydrates pending state: {:?}",
        snapshot.retries
    );
    assert_eq!(
        stored_job_state(&harness.store, "job_42").await.as_deref(),
        Some("cancelled")
    );
}
