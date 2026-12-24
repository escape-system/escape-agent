use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use escape_llm::LlmEvent;

use crate::support::{Harness, Script, assistants, call, wait_until_active};

#[tokio::test]
async fn delete_cancels_a_hanging_provider_call_before_removing_rows() {
    let harness = Harness::new(vec![Script::HangAfter(vec![LlmEvent::StepStart])], None).await;
    let (status, _) = harness.prompt("hang").await;
    assert_eq!(status, StatusCode::OK);
    wait_until_active(&harness).await;

    let deadline = Instant::now() + Duration::from_secs(5);
    while assistants(&harness.messages().await).is_empty() {
        assert!(
            Instant::now() < deadline,
            "hanging step never created an assistant message"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    let mut events = harness.bus.subscribe();
    let started = Instant::now();
    let (status, body) = call(
        &harness.app,
        Method::DELETE,
        &format!("/api/session/{}", harness.session),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(body.is_none(), "{body:?}");
    let deleted_event = timeout_deleted_event(&mut events, &harness.session).await;
    assert!(
        deleted_event
            .location
            .as_ref()
            .is_some_and(|loc| !loc.directory.is_empty()),
        "session.deleted must carry location.directory: {deleted_event:?}"
    );
    assert!(deleted_event.durable.is_none());
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "DELETE waited on the provider stream for {:?}",
        started.elapsed()
    );
    assert!(
        harness
            .runtime
            .as_ref()
            .expect("runtime")
            .active()
            .is_empty(),
        "the provider call survived DELETE"
    );

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{}", harness.session),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "SessionNotFoundError");

    harness.runtime.expect("runtime").shutdown().await;
}

async fn timeout_deleted_event(
    rx: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<escape_types::EventEnvelope>>,
    session_id: &str,
) -> std::sync::Arc<escape_types::EventEnvelope> {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let event = rx.recv().await.expect("bus alive");
            if event.kind == "session.deleted" && event.data["sessionID"] == session_id {
                return event;
            }
        }
    })
    .await
    .expect("session.deleted event")
}
