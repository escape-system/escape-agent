use std::time::Duration;

use axum::http::{Method, StatusCode};
use serde_json::json;
use tokio::time::timeout;

use crate::support::{call, create_shell, echo_command, harness, sleeper, wait_exited};

#[tokio::test]
#[allow(clippy::too_many_lines)] // one linear round trip; splitting hides the cursor contract
async fn shell_round_trip_cursor_and_delete() {
    let harness = harness().await;
    let mut events = harness.state.bus().subscribe();
    let Some(created) = create_shell(&harness.state, &echo_command("shell-hello")).await else {
        return;
    };
    let info = &created["data"];
    let id = info["id"].as_str().expect("shell id").to_owned();
    assert!(id.starts_with("sh_"), "{info}");
    assert!(info["file"].as_str().is_some_and(|file| {
        std::path::Path::new(file)
            .extension()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|extension| extension.eq_ignore_ascii_case("out"))
    }));
    assert!(
        info["time"]["started"]
            .as_i64()
            .is_some_and(|time| time > 0)
    );
    assert_eq!(info["metadata"], json!({}));
    assert!(created["location"]["directory"].is_string());

    // `shell.created` is published with the same info.
    let mut seen_created = false;
    for _ in 0..8 {
        let Ok(event) = timeout(Duration::from_millis(250), events.recv()).await else {
            break;
        };
        let Ok(event) = event else { continue };
        if event.kind == "shell.created" {
            assert_eq!(event.data["info"]["id"], id.as_str());
            assert!(event.location.is_some());
            seen_created = true;
            break;
        }
    }
    assert!(seen_created, "shell.created was not published");

    let exited = wait_exited(&harness.state, &id).await;
    assert_eq!(exited["status"], "exited", "{exited}");
    assert_eq!(exited["exit"], 0, "{exited}");
    assert!(exited["time"]["completed"].as_i64().is_some());

    let (status, page) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}/output"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let output = &page["data"];
    assert!(
        output["output"]
            .as_str()
            .is_some_and(|text| text.contains("shell-hello")),
        "{output}"
    );
    let size = output["size"].as_u64().expect("size");
    assert_eq!(output["cursor"].as_u64(), Some(size));
    assert_eq!(output["truncated"], false);

    // Past the end: empty page pinned to the current size.
    let (status, empty) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}/output?cursor={size}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(empty["data"]["output"], "");
    assert_eq!(empty["data"]["cursor"].as_u64(), Some(size));
    assert_eq!(empty["data"]["size"].as_u64(), Some(size));

    // Limited pages advance the absolute cursor.
    let (_, first) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}/output?cursor=0&limit=4"),
        None,
        false,
    )
    .await;
    assert_eq!(first["data"]["cursor"].as_u64(), Some(4));
    assert_eq!(first["data"]["size"].as_u64(), Some(size));
    assert_eq!(first["data"]["output"].as_str().unwrap().len(), 4);
    let (_, second) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}/output?cursor=4&limit=4"),
        None,
        false,
    )
    .await;
    assert_eq!(second["data"]["cursor"].as_u64(), Some(8));

    // Invalid cursors are rejected, not guessed.
    let (status, error) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}/output?cursor=abc"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(error["_tag"], "InvalidRequestError");

    // Exited shells are retained by `get` but absent from `list`.
    let (_, listing) = call(&harness.state, Method::GET, "/api/shell", None, false).await;
    assert!(
        !listing["data"]
            .as_array()
            .unwrap()
            .iter()
            .any(|entry| entry["id"] == id.as_str()),
        "{listing}"
    );

    let file = exited["file"].as_str().unwrap().to_owned();
    assert!(std::path::Path::new(&file).is_file());
    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(!std::path::Path::new(&file).exists());
    let (status, missing) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["_tag"], "ShellNotFoundError");
}

#[tokio::test]
async fn deleting_a_running_shell_kills_it() {
    let harness = harness().await;
    let Some(created) = create_shell(&harness.state, sleeper()).await else {
        return;
    };
    let id = created["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(created["data"]["status"], "running");

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn timeout_kills_and_reports_timeout() {
    let harness = harness().await;
    let (status, created) = call(
        &harness.state,
        Method::POST,
        "/api/shell",
        Some(json!({ "command": sleeper(), "timeout": 100 })),
        false,
    )
    .await;
    if status != StatusCode::OK {
        eprintln!("skipping shell timeout test: create failed {status}: {created}");
        return;
    }
    let id = created["data"]["id"].as_str().unwrap().to_owned();
    let exited = wait_exited(&harness.state, &id).await;
    assert_eq!(exited["status"], "timeout", "{exited}");
    assert!(exited.get("exit").is_none(), "{exited}");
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

#[tokio::test]
async fn shell_unknown_ids_are_404() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.state,
        Method::GET,
        "/api/shell/sh_missing",
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body["_tag"], "ShellNotFoundError");

    let (status, _) = call(
        &harness.state,
        Method::GET,
        "/api/shell/sh_missing/output",
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        "/api/shell/sh_missing",
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

/// A shell record belongs to the project that created it: a caller scoped to
/// another project can neither read it nor kill it, and the owner keeps both.
#[tokio::test]
async fn shell_is_scoped_to_its_creating_location() {
    let harness = harness().await;
    let Some(created) = create_shell(&harness.state, sleeper()).await else {
        return;
    };
    let id = created["data"]["id"].as_str().expect("shell id").to_owned();
    let foreign = "foreign-shell-location";
    std::fs::create_dir_all(harness.state.directory().join(foreign)).unwrap();
    let query = format!("?location%5Bdirectory%5D={foreign}");

    let (status, missing) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}{query}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["_tag"], "ShellNotFoundError");

    let (status, missing) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/shell/{id}{query}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{missing}");
    assert_eq!(missing["_tag"], "ShellNotFoundError");

    // The foreign delete attempt did not kill the shell.
    let (status, own) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{own}");
    assert_eq!(own["data"]["status"], "running", "{own}");

    // The creating location still deletes it.
    let (status, _) = call(
        &harness.state,
        Method::DELETE,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(
        &harness.state,
        Method::GET,
        &format!("/api/shell/{id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}
