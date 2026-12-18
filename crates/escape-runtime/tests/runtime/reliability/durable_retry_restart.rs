//! Durable retry across repeated kill -9 restarts: attempt count/backoff
//! escalation and interrupt cancellation after restore (`docs/34` §5.4.3).

use std::sync::Arc;

use escape_jobs::{JobRecord, JobState};
use serde_json::json;

use super::durable_retry_support::*;
use crate::mission_recovery_helpers::{TestClock, wait_for};
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn restart_preserves_attempt_count_and_backoff_escalation() {
    let harness = Harness::new(
        vec![
            rate_limit_429(),
            rate_limit_429(),
            text_script("recovered on attempt two"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let clock = TestClock::new(2_000_000);
    let events1 = Arc::new(PersistingWakeEvents::default());
    let service1 = make_persisting_service(Arc::clone(&events1), Arc::clone(&clock));
    let runtime1 = harness.restart().with_jobs(Arc::clone(&service1));
    events1.attach(&harness.store, &runtime1);
    harness.enqueue("do work").await;
    runtime1.notify(&harness.session).await.expect("notify");
    runtime1
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("first turn settles on retry");

    let jobs1 = service1.jobs(None, true).await;
    let live1 = live_retry_jobs(&jobs1);
    assert_eq!(live1.len(), 1);
    let first_job = live1[0].clone();
    assert_eq!(retry_metadata(&first_job)["attempt"], json!(1));

    // First restart during attempt #1 backoff.
    let events2 = Arc::new(PersistingWakeEvents::default());
    let restored2 = restore_persisting_service(
        Arc::clone(&harness.store),
        Arc::clone(&events2),
        Arc::clone(&clock),
    )
    .await;
    let runtime2 = harness.restart().with_jobs(Arc::clone(&restored2));
    events2.attach(&harness.store, &runtime2);
    runtime2.start().await.expect("first restored start");
    let snap2 = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert_eq!(snap2.retries.len(), 1);
    assert_eq!(snap2.retries[0].attempt, 1);

    clock.advance(10_000);
    assert_eq!(restored2.tick_due().await, 1, "attempt #1 wakes once");
    wait_for("retry #2 scheduled", || async {
        harness.sink.count("session.retry.scheduled") == 2
    })
    .await;
    runtime2
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("failed resume settles on attempt two");
    wait_for_stored_job_state(&harness.store, &first_job.id, "succeeded").await;

    let jobs2 = restored2.jobs(None, true).await;
    let live2 = live_retry_jobs(&jobs2);
    assert_eq!(live2.len(), 1, "single live retry job: {jobs2:?}");
    let second_job = live2[0].clone();
    assert_ne!(second_job.id, first_job.id);
    let retry2 = retry_metadata(&second_job);
    assert_eq!(retry2["attempt"], json!(2));
    assert_eq!(retry2["delayMs"], json!(25_000));
    assert_eq!(
        retry2["atMs"].as_i64().expect("atMs")
            - retry2["scheduledAt"].as_i64().expect("scheduledAt"),
        25_000
    );
    assert_eq!(
        restored2.job(&first_job.id).await.expect("first_job").state,
        JobState::Succeeded { exit: 0 }
    );
    let mission = runtime1
        .active_mission(&harness.session)
        .await
        .expect("mission query")
        .expect("active mission");
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 20)
        .await
        .expect("deliveries");
    assert_eq!(deliveries.len(), 2, "one claim per attempt: {deliveries:?}");

    // Second restart during attempt #2 backoff: attempt count and backoff survive.
    let events3 = Arc::new(PersistingWakeEvents::default());
    let restored3 = restore_persisting_service(
        Arc::clone(&harness.store),
        Arc::clone(&events3),
        Arc::clone(&clock),
    )
    .await;
    let runtime3 = harness.restart().with_jobs(Arc::clone(&restored3));
    events3.attach(&harness.store, &runtime3);
    runtime3.start().await.expect("second restored start");
    let jobs3 = restored3.jobs(None, true).await;
    let live3 = live_retry_jobs(&jobs3);
    assert_eq!(
        live3.len(),
        1,
        "single live retry job after second restart: {jobs3:?}"
    );
    assert_eq!(live3[0].id, second_job.id);
    assert_eq!(retry_metadata(live3[0])["attempt"], json!(2));
    assert!(
        restored3.job(&first_job.id).await.is_none(),
        "terminal attempt #1 job is not restored as a live job"
    );
    let snap3 = runtime3.tree_runtime_snapshot(&harness.session).await;
    assert_eq!(snap3.retries.len(), 1);
    assert_eq!(snap3.retries[0].attempt, 2);
    assert_eq!(
        snap3.retries[0].at_ms,
        retry2["atMs"].as_i64().expect("atMs")
    );

    clock.advance(25_000);
    assert_eq!(restored3.tick_due().await, 1, "attempt #2 wakes once");
    wait_for("resumed attempt two answer", || async {
        has_assistant_text(&harness, "recovered on attempt two").await
    })
    .await;
    runtime3
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("attempt two settles");
    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "initial failure plus two resumed attempts"
    );
    for request in &requests {
        assert_eq!(request.model.model.model_id, "alpha");
        assert_eq!(request.model.model.provider_id, "test");
    }
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
    let snap_after = runtime3.tree_runtime_snapshot(&harness.session).await;
    assert!(snap_after.retries.is_empty());
    let final_jobs = restored3.jobs(None, true).await;
    assert!(live_retry_jobs(&final_jobs).is_empty());
}

#[tokio::test]
async fn interrupt_cancels_restored_pending_retry() {
    let harness = Harness::new(vec![rate_limit_429()], Arc::new(AllowAll), json!({}), None).await;
    let clock = TestClock::new(3_000_000);
    let events1 = Arc::new(PersistingWakeEvents::default());
    let service1 = make_persisting_service(Arc::clone(&events1), Arc::clone(&clock));
    let runtime1 = harness.restart().with_jobs(Arc::clone(&service1));
    events1.attach(&harness.store, &runtime1);
    harness.enqueue("do work").await;
    runtime1.notify(&harness.session).await.expect("notify");
    runtime1
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("turn settles on retry");
    let jobs = service1.jobs(None, true).await;
    let live = live_retry_jobs(&jobs);
    assert_eq!(live.len(), 1);
    let job_id = live[0].id.clone();

    let events2 = Arc::new(PersistingWakeEvents::default());
    let restored = restore_persisting_service(
        Arc::clone(&harness.store),
        Arc::clone(&events2),
        Arc::clone(&clock),
    )
    .await;
    let runtime2 = harness.restart().with_jobs(Arc::clone(&restored));
    events2.attach(&harness.store, &runtime2);
    runtime2.start().await.expect("restored start");
    let before = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert_eq!(before.retries.len(), 1);

    let stopped = runtime2
        .interrupt(&harness.session)
        .await
        .expect("interrupt restored retry");
    assert!(stopped, "interrupt must cancel restored pending retry");
    let cancelled = restored.job(&job_id).await.expect("restored job");
    assert!(
        matches!(cancelled.state, JobState::Cancelled),
        "{:?}",
        cancelled.state
    );
    assert!(harness.sink.has("session.execution.interrupted"));
    assert!(
        harness
            .sink
            .data("session.status")
            .iter()
            .any(|data| data["status"]["type"] == json!("idle")),
        "user interrupt publishes idle status"
    );
    assert!(!runtime2.cancel_session_retry(&harness.session).await);
    let after = runtime2.tree_runtime_snapshot(&harness.session).await;
    assert!(after.retries.is_empty(), "{:?}", after.retries);
    assert!(after.busy_sessions.is_empty(), "{:?}", after.busy_sessions);

    let stored = harness.store.jobs_all().await.expect("stored jobs");
    let stored_row = stored
        .into_iter()
        .find(|value| value["id"] == json!(job_id))
        .expect("retry job row");
    let record: JobRecord = serde_json::from_value(stored_row).expect("job record");
    assert!(matches!(record.state, JobState::Cancelled));
    clock.advance(10_000);
    assert_eq!(restored.tick_due().await, 0);
    assert_eq!(
        harness.model.calls(),
        1,
        "cancelled retry never calls the model again"
    );
}
