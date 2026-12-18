use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::json;
use tokio::time::timeout;

use crate::support::{WAIT, call, harness, session_id_command, sleeper, wait_exited};

#[tokio::test]
async fn session_shell_uses_session_directory_and_requires_session() {
    let harness = harness().await;
    let (status, session) = call(
        &harness.state,
        Method::POST,
        "/api/session",
        Some(json!({ "title": "shell session" })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let sid = session["data"]["id"].as_str().unwrap().to_owned();

    let (status, _) = call(
        &harness.state,
        Method::POST,
        &format!("/api/session/{sid}/shell"),
        Some(json!({ "command": sleeper() })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // The shell is running with the session metadata and directory.
    let (_, listing) = call(&harness.state, Method::GET, "/api/shell", None, false).await;
    let found = listing["data"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["metadata"]["sessionID"] == sid.as_str())
        .cloned()
        .expect("session shell in list");
    assert_eq!(found["metadata"]["background"], true);
    assert_eq!(
        found["cwd"].as_str().unwrap(),
        session["data"]["location"]["directory"].as_str().unwrap()
    );
    let id = found["id"].as_str().unwrap().to_owned();
    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, error) = call(
        &harness.state,
        Method::POST,
        "/api/session/ses_missing/shell",
        Some(json!({ "command": "echo nope" })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(error["_tag"], "SessionNotFoundError");
}

#[tokio::test]
async fn session_shell_exports_the_session_id_and_records_metadata() {
    let harness = harness().await;
    let (status, session) = call(
        &harness.state,
        Method::POST,
        "/api/session",
        Some(json!({ "title": "shell env session" })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let sid = session["data"]["id"].as_str().unwrap().to_owned();

    let (status, body) = call(
        &harness.state,
        Method::POST,
        &format!("/api/session/{sid}/shell"),
        Some(json!({ "command": session_id_command() })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");

    // The endpoint answers 204, so the running shell is located by the session
    // metadata it records. It sleeps briefly, keeping that window reliable.
    let found = timeout(WAIT, async {
        loop {
            let (_, listing) = call(&harness.state, Method::GET, "/api/shell", None, false).await;
            if let Some(entry) = listing["data"]
                .as_array()
                .unwrap()
                .iter()
                .find(|entry| entry["metadata"]["sessionID"] == sid.as_str())
            {
                return entry.clone();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("session shell was never listed while running");
    assert_eq!(found["metadata"]["sessionID"], sid.as_str());
    assert_eq!(found["metadata"]["background"], true);
    let id = found["id"].as_str().expect("shell id").to_owned();

    let exited = wait_exited(&harness.state, &id).await;
    assert_eq!(exited["status"], "exited", "{exited}");
    assert_eq!(exited["exit"], 0, "{exited}");

    let (status, page) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}/output"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    let output = page["data"]["output"].as_str().expect("output text");
    assert!(
        output.contains(sid.as_str()),
        "shell output did not contain the session id: {page}"
    );

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}
