//! Mission route error contracts: 404 missing session/mission and 503 when the
//! runtime is unavailable (`docs/34-mission-runtime.md` §5.1.5, §8.1).

use axum::http::{Method, StatusCode};

use crate::mission_support::offline_harness;
use crate::waits_support::{WaitHarness, call};

#[tokio::test]
async fn mission_routes_return_404_for_missing_session_or_mission() {
    let harness = WaitHarness::new(vec![]).await;
    let sid = harness.session.clone();

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/session/ses_missing_mission/mission",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "SessionNotFoundError");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/session/ses_missing_mission/mission/checkpoint",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "SessionNotFoundError");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{sid}/mission"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "MissionNotFoundError");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/mission/checkpoint"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "MissionNotFoundError");
}

#[tokio::test]
async fn mission_routes_return_503_when_runtime_is_unavailable() {
    let harness = offline_harness().await;
    let sid = harness.session.clone();

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/session/{sid}/mission"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.expect("error")["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        &format!("/api/session/{sid}/mission/checkpoint"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body.expect("error")["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/session/ses_missing_offline/mission",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.expect("error")["_tag"], "SessionNotFoundError");
}
