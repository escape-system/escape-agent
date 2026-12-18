//! Durable retry backoff policy: explicit provider `Retry-After` is honored and
//! the bounded exponential backoff / max-attempt schedule is preserved
//! (`docs/34` §5.4.3).

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use escape_jobs::JobState;
use escape_llm::{FailureKind, LlmError, LlmEvent, LlmRequest, LlmStream};
use escape_runtime::{ModelClient, Runtime};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::json;

use super::durable_retry_support::*;
use crate::mission_recovery_helpers::{TestClock, wait_for};
use crate::support::*;

struct RetryAfterModel {
    calls: AtomicUsize,
    requests: Mutex<Vec<LlmRequest>>,
}

impl RetryAfterModel {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            calls: AtomicUsize::new(0),
            requests: Mutex::new(Vec::new()),
        })
    }

    fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl ModelClient for RetryAfterModel {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        self.requests.lock().expect("requests").push(request);
        let call = self.calls.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            if call == 0 {
                return Err(LlmError::Http {
                    status: 429,
                    message: "Too Many Requests".to_owned(),
                    retry_after_ms: Some(120_000),
                });
            }
            let text = "resumed with retry-after model";
            Ok(stream::iter(vec![
                LlmEvent::StepStart,
                LlmEvent::TextStart,
                LlmEvent::TextDelta {
                    delta: text.to_owned(),
                },
                LlmEvent::TextEnd {
                    text: text.to_owned(),
                },
                LlmEvent::Finish {
                    reason: "stop".to_owned(),
                    usage: usage(),
                },
            ])
            .boxed())
        })
    }
}

fn backoff_rate_limit_429() -> Script {
    Script::Failure {
        kind: FailureKind::RateLimit,
        message: "HTTP 429 Too Many Requests".to_owned(),
    }
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn explicit_retry_after_is_honored_and_resumes_same_model() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let model = RetryAfterModel::new();
    let clock = TestClock::new(5_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let service = make_persisting_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = Runtime::new_with_model_client(harness.config.clone(), Arc::clone(&model) as _)
        .with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);

    harness.enqueue("do work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("turn settles on retry");

    let jobs = service.jobs(None, true).await;
    let live = live_retry_jobs(&jobs);
    assert_eq!(live.len(), 1, "{jobs:?}");
    let job = live[0].clone();
    let retry = retry_metadata(&job);
    assert_eq!(retry["attempt"], json!(1));
    assert_eq!(retry["delayMs"], json!(120_000), "Retry-After honored");
    assert_eq!(
        retry["atMs"].as_i64().expect("atMs") - retry["scheduledAt"].as_i64().expect("scheduledAt"),
        120_000
    );
    match job.state {
        JobState::Scheduled { run_at_ms } => assert_eq!(run_at_ms, 5_000_000 + 120_000),
        other => panic!("expected scheduled retry, got {other:?}"),
    }
    let scheduled = harness.sink.data("session.retry.scheduled");
    assert_eq!(scheduled.len(), 1);
    assert_eq!(scheduled[0]["attempt"], json!(1));
    assert_eq!(scheduled[0]["at"], json!(retry["atMs"]));
    assert_eq!(scheduled[0]["error"]["status"], json!(429));
    assert_eq!(scheduled[0]["error"]["retryAfterMs"], json!(120_000));

    let requests = model.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].model.model.model_id, "alpha");

    clock.advance(120_000);
    assert_eq!(
        service.tick_due().await,
        1,
        "retry fires at Retry-After deadline"
    );
    wait_for("resumed retry-after answer", || async {
        has_assistant_text(&harness, "resumed with retry-after model").await
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("resumed turn settles");

    let requests = model.requests();
    assert_eq!(requests.len(), 2, "one failed call plus one resumed call");
    for request in &requests {
        assert_eq!(request.model.model.model_id, "alpha");
        assert_eq!(request.model.model.provider_id, "test");
    }
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
    let after = runtime.tree_runtime_snapshot(&harness.session).await;
    assert!(after.retries.is_empty());
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn backoff_schedule_and_max_attempts_are_preserved() {
    let scripts = (0..5).map(|_| backoff_rate_limit_429()).collect::<Vec<_>>();
    let harness = Harness::new(scripts, Arc::new(AllowAll), json!({}), None).await;
    let clock = TestClock::new(7_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let service = make_persisting_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);

    harness.enqueue("loop work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("initial failure settles on retry");

    let delays = [10_000_i64, 25_000, 60_000, 120_000];
    for attempt in 1..=4_u32 {
        wait_for(&format!("retry attempt {attempt} scheduled"), || async {
            service
                .jobs(None, true)
                .await
                .iter()
                .filter(|job| is_live_auto_retry(job))
                .any(|job| retry_metadata(job)["attempt"] == json!(attempt))
        })
        .await;
        let jobs = service.jobs(None, true).await;
        let live = live_retry_jobs(&jobs);
        assert_eq!(
            live.len(),
            1,
            "exactly one live retry at attempt {attempt}: {jobs:?}"
        );
        let job = live[0];
        let retry = retry_metadata(job);
        let delay = delays[usize::try_from(attempt - 1).expect("index")];
        assert_eq!(retry["attempt"], json!(attempt));
        assert_eq!(retry["maxAttempts"], json!(4));
        assert_eq!(retry["delayMs"], json!(delay), "attempt {attempt} backoff");
        assert_eq!(
            retry["atMs"].as_i64().expect("atMs")
                - retry["scheduledAt"].as_i64().expect("scheduledAt"),
            delay
        );
        assert_eq!(retry["error"]["status"], json!(429));
        assert!(
            job.prompt
                .as_deref()
                .unwrap_or_default()
                .contains(&format!("[Auto-Retry #{attempt}/4]")),
            "prompt label: {:?}",
            job.prompt
        );
        assert_eq!(
            harness.sink.count("session.retry.scheduled"),
            usize::try_from(attempt).expect("count"),
            "one retry.scheduled event per attempt"
        );

        clock.advance(delay);
        assert_eq!(
            service.tick_due().await,
            1,
            "attempt {attempt} fires exactly once"
        );
        if attempt < 4 {
            wait_for(
                &format!("retry attempt {} scheduled", attempt + 1),
                || async {
                    harness.sink.count("session.retry.scheduled")
                        == usize::try_from(attempt + 1).expect("count")
                },
            )
            .await;
        } else {
            wait_for("terminal failure after max attempts", || async {
                harness.sink.has("session.execution.failed")
            })
            .await;
        }
        runtime
            .wait_idle(&harness.session, IDLE_WAIT)
            .await
            .expect("each resumed attempt settles");
    }

    let retries = harness.sink.data("session.retry.scheduled");
    let attempts = retries
        .iter()
        .map(|data| data["attempt"].as_u64().expect("attempt"))
        .collect::<Vec<_>>();
    assert_eq!(attempts, vec![1, 2, 3, 4], "bounded retry attempts");
    assert_eq!(harness.sink.count("session.execution.failed"), 1);
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
    assert_eq!(
        harness.model.calls(),
        5,
        "initial + four retries, then stop"
    );
    for request in harness.model.requests() {
        assert_eq!(request.model.model.model_id, "alpha");
        assert_eq!(request.model.model.provider_id, "test");
    }
    let after_jobs = service.jobs(None, true).await;
    assert!(
        live_retry_jobs(&after_jobs).is_empty(),
        "no pending retry after the max-attempt failure: {after_jobs:?}"
    );
    let after = runtime.tree_runtime_snapshot(&harness.session).await;
    assert!(after.retries.is_empty(), "{:?}", after.retries);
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
    assert_eq!(deliveries.len(), 4, "one idempotency claim per attempt");
}
