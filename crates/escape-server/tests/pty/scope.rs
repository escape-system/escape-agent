use axum::http::{Method, StatusCode};
use serde_json::json;

use crate::support::{call, create_pty, harness};

#[tokio::test]
#[allow(clippy::too_many_lines)] // one linear scoping matrix
async fn pty_is_scoped_to_its_creating_location() {
    let harness = harness().await;
    let Some((id, _)) = create_pty(&harness).await else {
        return;
    };
    let foreign = "foreign-pty-location";
    std::fs::create_dir_all(harness.state.directory().join(foreign)).unwrap();
    let query = format!("?location%5Bdirectory%5D={foreign}");

    // The creating location still lists and reads it.
    let (status, own) = call(&harness.state, Method::GET, "/api/pty", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        own["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id.as_str()),
        "{own}"
    );

    // A foreign location neither lists nor reads it.
    let (status, listed) = call(
        &harness.state,
        Method::GET,
        &format!("/api/pty{query}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        !listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id.as_str()),
        "{listed}"
    );

    let (status, missing) = call(
        &harness.state,
        Method::GET,
        &format!("/api/pty/{id}{query}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["_tag"], "PtyNotFoundError");

    let (status, _) = call(
        &harness.state,
        Method::PUT,
        &format!("/api/pty/{id}{query}"),
        Some(json!({ "title": "hijacked" })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, own) = call(
        &harness.state,
        Method::GET,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(own["data"]["title"], "test terminal");

    let (status, _) = call(
        &harness.state,
        Method::POST,
        &format!("/api/pty/{id}/connect-token{query}"),
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/pty/{id}{query}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // A ticket is minted against the stored location and still works there.
    let (status, _) = call(
        &harness.state,
        Method::POST,
        &format!("/api/pty/{id}/connect-token"),
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
