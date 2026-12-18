use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use escape_llm::{LlmClient, LlmEvent, RetryPolicy, Timeouts};

use crate::support::{collect, no_retry, request, spawn, stream_error};

#[tokio::test(flavor = "multi_thread")]
async fn retry_after_is_honored() {
    let (base, server, fake) = spawn().await;
    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::fixed(
            Duration::from_millis(5),
            Duration::from_millis(10),
            10,
        ));
    let started = Instant::now();
    let events = collect(
        client
            .stream(request("test/alpha", format!("{base}/retry")))
            .await
            .unwrap(),
    )
    .await;
    let elapsed = started.elapsed();
    server.abort();
    assert_eq!(fake.hits.load(Ordering::SeqCst), 2);
    assert!(elapsed >= Duration::from_millis(45), "{elapsed:?}");
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::Finish { reason, .. } if reason == "stop"
    )));
}

#[tokio::test(flavor = "multi_thread")]
async fn header_timeout_is_typed() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::fixed(
            Duration::from_millis(1),
            Duration::from_millis(2),
            2,
        ))
        .with_timeouts(Timeouts {
            header: Duration::from_millis(50),
            chunk: Duration::from_secs(1),
            total: None,
        });
    let Err(error) = client
        .stream(request("test/alpha", format!("{base}/slow")))
        .await
    else {
        panic!("expected a timeout");
    };
    server.abort();
    assert!(error.to_string().contains("timed out"), "{error}");
}

#[tokio::test(flavor = "multi_thread")]
async fn chunk_timeout_closes_stream_with_provider_error() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_timeouts(Timeouts {
        header: Duration::from_secs(1),
        chunk: Duration::from_millis(100),
        total: None,
    });
    let started = Instant::now();
    let events = collect(
        client
            .stream(request("test/alpha", format!("{base}/stall")))
            .await
            .unwrap(),
    )
    .await;
    server.abort();
    assert!(started.elapsed() < Duration::from_secs(2));
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::ProviderError { message } if message.contains("chunk timed out")
    )));
    assert!(events.contains(&LlmEvent::TextDelta {
        delta: "start".to_string()
    }));
}

#[tokio::test(flavor = "multi_thread")]
async fn total_timeout_closes_stream() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_timeouts(Timeouts {
        header: Duration::from_secs(1),
        chunk: Duration::from_secs(2),
        total: Some(Duration::from_millis(150)),
    });
    let events = collect(
        client
            .stream(request("test/alpha", format!("{base}/stall")))
            .await
            .unwrap(),
    )
    .await;
    server.abort();
    assert!(events.iter().any(|event| matches!(
        event,
        LlmEvent::ProviderError { message } if message.contains("total timeout")
    )));
}

/// Test A: `Retry-After: 28` reaches the retry decision and yields >= 28 s.
#[tokio::test(flavor = "multi_thread")]
async fn retry_after_header_reaches_the_retry_decision() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let error = stream_error(&client, request("test/alpha", format!("{base}/hint28"))).await;
    server.abort();
    assert!(error.is_retryable(), "{error}");
    assert_eq!(error.retry_after_ms(), Some(28_000), "{error}");
    let delay = client
        .retry_policy()
        .delay(1, error.retry_after_ms().map(Duration::from_millis));
    assert!(delay >= Duration::from_secs(28), "{delay:?}");
}

/// Test B: a 503 without `Retry-After` carries no hint and falls back to
/// exponential backoff.
#[tokio::test(flavor = "multi_thread")]
async fn missing_retry_after_header_yields_no_hint() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let error = stream_error(&client, request("test/alpha", format!("{base}/noheader"))).await;
    server.abort();
    assert_eq!(error.retry_after_ms(), None, "{error}");
    assert!(error.is_retryable(), "{error}");
    assert_eq!(
        client.retry_policy().delay(1, None),
        Duration::from_millis(1)
    );
}

/// Test C: `Retry-After: banana` is ignored, not zero, and does not panic.
#[tokio::test(flavor = "multi_thread")]
async fn malformed_retry_after_header_is_ignored_over_http() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let error = stream_error(&client, request("test/alpha", format!("{base}/banana"))).await;
    server.abort();
    assert_eq!(error.retry_after_ms(), None, "{error}");
    assert!(error.is_retryable(), "{error}");
}

/// Test D: `Retry-After: 100000` is parsed and then clamped to the 60 s cap.
#[tokio::test(flavor = "multi_thread")]
async fn absurd_retry_after_header_is_clamped_over_http() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let error = stream_error(&client, request("test/alpha", format!("{base}/absurd"))).await;
    server.abort();
    assert_eq!(error.retry_after_ms(), Some(100_000_000), "{error}");
    let delay = client
        .retry_policy()
        .delay(1, error.retry_after_ms().map(Duration::from_millis));
    assert_eq!(delay, Duration::from_secs(60), "{delay:?}");
}

/// Test E: the HTTP-date form parses end to end and stays bounded by the cap.
#[tokio::test(flavor = "multi_thread")]
async fn http_date_retry_after_parses_over_http() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new().unwrap().with_retry_policy(no_retry());
    let error = stream_error(&client, request("test/alpha", format!("{base}/date"))).await;
    server.abort();
    let hint = error
        .retry_after_ms()
        .unwrap_or_else(|| panic!("HTTP-date hint missing: {error}"));
    assert!(hint > 60_000, "{hint} ms");
    let delay = client
        .retry_policy()
        .delay(1, Some(Duration::from_millis(hint)));
    assert_eq!(delay, Duration::from_secs(60), "{delay:?}");
}

/// Retryability classification is unchanged: a 400 is returned at once even
/// when the server attaches a hint.
#[tokio::test(flavor = "multi_thread")]
async fn non_retryable_failure_is_returned_immediately() {
    let (base, server, _) = spawn().await;
    let client = LlmClient::new()
        .unwrap()
        .with_retry_policy(RetryPolicy::fixed(
            Duration::from_millis(1),
            Duration::from_millis(2),
            10,
        ));
    let started = Instant::now();
    let error = stream_error(&client, request("test/alpha", format!("{base}/badreq"))).await;
    let elapsed = started.elapsed();
    server.abort();
    assert!(!error.is_retryable(), "{error}");
    assert!(elapsed < Duration::from_secs(1), "{elapsed:?}");
}
