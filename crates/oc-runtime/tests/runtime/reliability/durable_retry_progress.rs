//! Durability of retry streak lifecycle: step progress clears the retry streak
//! and a later independent failure starts again at attempt #1 with a fresh
//! idempotency key (`docs/34` §5.4.3).

use std::sync::Arc;

use serde_json::json;

use super::durable_retry_support::*;
use crate::mission_recovery_helpers::{TestClock, wait_for};
use crate::support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn progress_clears_retry_streak_and_next_failure_starts_at_attempt_one() {
    let harness = Harness::new(
        vec![
            rate_limit_429(),
            text_script("first retry succeeded"),
            rate_limit_429(),
            text_script("second retry succeeded"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let clock = TestClock::new(4_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let service = make_persisting_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);

    harness.enqueue("first task").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("first failure settles on retry");
    let jobs = service.jobs(None, true).await;
    let live = live_retry_jobs(&jobs);
    assert_eq!(live.len(), 1);
    let first_key = retry_metadata(live[0])["idempotencyKey"]
        .as_str()
        .expect("key")
        .to_owned();
    assert_eq!(retry_metadata(live[0])["attempt"], json!(1));

    clock.advance(10_000);
    assert_eq!(service.tick_due().await, 1);
    wait_for("first retry answer", || async {
        has_assistant_text(&harness, "first retry succeeded").await
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("first resumed turn settles");
    let cleared = runtime.tree_runtime_snapshot(&harness.session).await;
    assert!(
        cleared.retries.is_empty(),
        "progress clears retry: {:?}",
        cleared.retries
    );

    // A later independent failure starts a fresh attempt-1 streak with its own key.
    harness.enqueue("second task").await;
    runtime
        .notify(&harness.session)
        .await
        .expect("notify second");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("second failure settles on retry");
    let jobs_after_second = service.jobs(None, true).await;
    let live_second = live_retry_jobs(&jobs_after_second);
    assert_eq!(
        live_second.len(),
        1,
        "one live retry: {jobs_after_second:?}"
    );
    let second_retry = retry_metadata(live_second[0]);
    assert_eq!(
        second_retry["attempt"],
        json!(1),
        "streak reset after progress"
    );
    assert_eq!(second_retry["delayMs"], json!(10_000));
    let second_key = second_retry["idempotencyKey"].as_str().expect("key");
    assert_ne!(
        second_key, first_key,
        "new failure gets a fresh idempotency key"
    );
    let mission = runtime
        .active_mission(&harness.session)
        .await
        .expect("mission query")
        .expect("active mission");
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 20)
        .await
        .expect("deliveries");
    assert_eq!(deliveries.len(), 2, "{deliveries:?}");

    clock.advance(10_000);
    assert_eq!(service.tick_due().await, 1);
    wait_for("second retry answer", || async {
        has_assistant_text(&harness, "second retry succeeded").await
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("second resumed turn settles");
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert_eq!(request.model.model.model_id, "alpha");
    }
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
}
