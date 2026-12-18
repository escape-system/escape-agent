//! Provider retry reliability: transient 503 failures arm a durable retry job that
//! Stop cancels, and structured LLM HTTP errors preserve status plus retry-after.

use std::sync::Arc;

use escape_jobs::{JobKind, JobState};
use escape_llm::FailureKind;
use serde_json::json;

use super::helpers::make_job_service;
use crate::support::*;

#[tokio::test]
async fn transient_503_schedules_retry_job_and_interrupt_cancels_cleanly() {
    let service = make_job_service();
    // Script enough 503 Transport failures to exhaust in-step attempts.
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
            Script::Failure {
                kind: FailureKind::Transport,
                message: "HTTP 503 Service Unavailable".to_owned(),
            },
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));

    // Seed an assistant message or prompt directly: stream_model_attempts writes the assistant row first.
    harness.enqueue("do work").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("actor exited");

    // Scheduled retry job must exist (`JobKind::Prompt` labeled `runtime:auto_retry`),
    // `session.retry.scheduled` and `session.status { type: "retry" }` emitted,
    // and `session.execution.failed` suppressed while recoverable retry is armed.
    assert!(
        harness.sink.has("session.retry.scheduled"),
        "expected session.retry.scheduled event, saw: {:?}",
        harness.sink.kinds()
    );
    let statuses = harness.sink.data("session.status");
    assert!(
        statuses.iter().any(|d| d["status"]["type"] == "retry"),
        "expected SessionStatus::Retry event, saw: {statuses:?}"
    );
    assert!(
        !harness.sink.has("session.execution.failed"),
        "recoverable retry must not drop to terminal failed: {:?}",
        harness.sink.kinds()
    );

    let jobs = service.jobs(None, false).await;
    let retry_job = jobs
        .iter()
        .find(|j| j.kind == JobKind::Prompt && j.label.as_deref() == Some("runtime:auto_retry"))
        .expect("scheduled auto_retry prompt job");
    assert!(matches!(retry_job.state, JobState::Scheduled { .. }));

    // Pressing Stop (`interrupt`) cancels the retry job and moves session to Idle.
    let stopped = runtime
        .interrupt(&harness.session)
        .await
        .expect("interrupt");
    assert!(stopped, "interrupt must cancel pending retry countdown");

    let cancelled = service.job(&retry_job.id).await.expect("job");
    assert!(matches!(cancelled.state, JobState::Cancelled));
    assert!(harness.sink.has("session.execution.interrupted"));
    assert!(
        harness
            .sink
            .data("session.status")
            .iter()
            .any(|d| d["status"]["type"] == "idle")
    );
}

#[test]
fn structured_llm_http_error_preserves_status_and_retry_after_with_provider_tag() {
    let err = escape_runtime::RuntimeError::Llm(escape_llm::LlmError::Http {
        status: 429,
        message: "rate limited".to_owned(),
        retry_after_ms: Some(3_500),
    });
    let structured = err.structured();
    assert_eq!(structured.kind, "ProviderError");
    assert_eq!(structured.status, Some(429));
    assert_eq!(structured.retry_after_ms, Some(3_500));
}
