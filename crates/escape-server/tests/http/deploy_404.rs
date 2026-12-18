//! Unknown service/repo/session 404 mapping for `POST /api/job/deploy`.

use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::deploy_routes::{COPY_MANIFEST, new_fixture};
use crate::waits_support::call;

#[tokio::test]
async fn deploy_route_404_for_unknown_service_repo_and_session() {
    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    let (status, body) = call(
        &fixture.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "missing"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceNotFoundError");
    let (status, body) = call(
        &fixture.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api", "repoID": "other"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "RepoNotFoundError");
    let (status, body) = call(
        &fixture.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api", "sessionID": "ses_unknown"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "SessionNotFoundError");
    assert_eq!(body["sessionID"], "ses_unknown");
    assert!(fixture.jobs.jobs(None, true).await.is_empty());
}
