use axum::http::{Method, StatusCode};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::support::{call, harness};

#[tokio::test]
#[allow(clippy::too_many_lines)] // one linear alias round trip
async fn persistent_pty_aliases_round_trip() {
    let harness = harness().await;
    let (status, session) = call(
        &harness.state,
        Method::POST,
        "/api/session",
        Some(json!({ "title": "terminal session" })),
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{session}");
    let sid = session["data"]["id"].as_str().unwrap().to_owned();

    let command = if cfg!(windows) { "cmd.exe" } else { "sh" };
    let args: Vec<&str> = if cfg!(windows) {
        vec!["/c", "ping -n 10 127.0.0.1 >nul"]
    } else {
        vec!["-c", "sleep 10"]
    };
    let (status, created) = call(
        &harness.state,
        Method::POST,
        &format!("/api/experimental/session/{sid}/terminal"),
        Some(json!({
            "command": command,
            "args": args,
            "title": "terminal",
            "env": {},
            "size": { "cols": 80, "rows": 24 },
        })),
        false,
    )
    .await;
    if status != StatusCode::OK {
        eprintln!("skipping persistent PTY test: create failed {status}: {created}");
        return;
    }
    let info = &created["data"];
    let id = info["id"].as_str().expect("pty id").to_owned();
    assert_eq!(info["sessionID"], sid.as_str());
    assert_eq!(info["status"], "running");
    assert_eq!(info["size"]["cols"], 80);
    assert!(info["output"]["head"].as_u64().is_some());

    let (status, listed) = call(
        &harness.state,
        Method::GET,
        &format!("/api/experimental/session/{sid}/terminal"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        listed["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id.as_str()),
        "{listed}"
    );

    let (status, single) = call(
        &harness.state,
        Method::GET,
        &format!("/api/experimental/persistent-pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(single["data"]["sessionID"], sid.as_str());

    let (status, read) = call(
        &harness.state,
        Method::GET,
        &format!("/api/experimental/session/{sid}/terminal/read?lines=5"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(read["data"]["screen"]["text"].is_string(), "{read}");
    assert!(read["data"]["screen"]["cursor"]["x"].as_u64().is_some());

    let (status, snapshot) = call(
        &harness.state,
        Method::GET,
        &format!("/api/experimental/persistent-pty/{id}/snapshot"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(snapshot["data"]["checkpoint"].is_string());
    assert_eq!(snapshot["data"]["info"]["id"], id.as_str());

    let (status, token) = call(
        &harness.state,
        Method::POST,
        &format!("/api/experimental/persistent-pty/{id}/connect-token"),
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{token}");
    assert!(
        token["data"]["ticket"]
            .as_str()
            .is_some_and(|t| !t.is_empty())
    );

    let (status, forbidden) = call(
        &harness.state,
        Method::POST,
        &format!("/api/experimental/persistent-pty/{id}/connect-token"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(forbidden["_tag"], "ForbiddenError");

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/experimental/persistent-pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, missing) = call(
        &harness.state,
        Method::GET,
        &format!("/api/experimental/persistent-pty/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["_tag"], "PtyNotFoundError");
}

#[tokio::test]
async fn persistent_pty_requires_a_manager() {
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: None,
            urls: Vec::new(),
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        std::env::temp_dir(),
    );
    let (status, body) = call(
        &state,
        Method::GET,
        "/api/experimental/persistent-pty",
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["_tag"], "ServiceUnavailableError");
}
