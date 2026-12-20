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

#[tokio::test]
#[allow(clippy::too_many_lines)] // one sequential scenario covering 404/running/killed/completed/failed job routes
async fn shell_routes_proxy_job_ids_inspect_output_cancel_and_404() {
    use std::path::PathBuf;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicI64, Ordering};

    use escape_jobs::{
        BoxFuture, Clock, Job, JobConfig, JobEvents, JobKind, JobRunner, JobService, NewJob,
        RunnerResult,
    };

    #[derive(Debug, Default)]
    struct TestClock(AtomicI64);
    impl Clock for TestClock {
        fn now_ms(&self) -> i64 {
            self.0.fetch_add(10, Ordering::SeqCst) + 1_000
        }
        fn mono_ms(&self) -> i64 {
            self.now_ms()
        }
    }

    #[derive(Debug, Default)]
    struct NoEvents;
    impl JobEvents for NoEvents {
        fn changed(&self, _job: &Job) {}
    }

    struct CaptureRunner {
        output_file: PathBuf,
    }
    impl JobRunner for CaptureRunner {
        fn run<'a>(&'a self, job: &'a Job) -> BoxFuture<'a, RunnerResult> {
            let path = self.output_file.clone();
            let command = job.command.clone();
            Box::pin(async move {
                if command == "fail-job" {
                    return RunnerResult::failure(2, "boom");
                }
                std::fs::write(&path, "0123456789abcdef").unwrap();
                RunnerResult::success().with_output_path(path)
            })
        }
    }

    let harness = harness().await;
    let out_dir = tempfile::tempdir().unwrap();
    let output_file = out_dir.path().join("job.out");
    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(CaptureRunner { output_file }),
        Arc::new(NoEvents),
        Arc::new(TestClock::default()),
    ));
    let state = harness.state.clone().with_jobs(Arc::clone(&jobs));

    // Unknown job IDs return 404 ShellNotFoundError on get, output, and delete.
    for (method, path) in [
        (Method::GET, "/api/shell/job_missing"),
        (Method::GET, "/api/shell/job_missing/output"),
        (Method::DELETE, "/api/shell/job_missing"),
    ] {
        let (status, body) = call(&state, method, path, None, false).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {body}");
        assert_eq!(body["_tag"], "ShellNotFoundError", "{path}: {body}");
    }

    // Held job: inspect reports running without exit/completed, output is empty, DELETE cancels with 204.
    let held_id = jobs
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "cargo test --held".to_owned(),
                cwd: harness.state.directory().to_path_buf(),
                priority: 0,
                owner_session: None,
                notify_session_id: None,
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: true,
                schedule: None,
            },
        )
        .await
        .unwrap();
    assert!(held_id.starts_with("job_"), "{held_id}");

    // `GET /api/shell` remains unchanged and excludes jobs.
    let (status, listing) = call(&state, Method::GET, "/api/shell", None, false).await;
    assert_eq!(status, StatusCode::OK);
    assert!(
        listing["data"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["id"] != held_id.as_str()),
        "{listing}"
    );

    let (status, info) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{held_id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{info}");
    assert_eq!(info["data"]["id"], held_id);
    assert_eq!(info["data"]["command"], "cargo test --held");
    assert_eq!(info["data"]["status"], "running");
    assert!(info["data"].get("exit").is_none(), "{info}");
    assert!(info["data"]["location"]["directory"].is_string(), "{info}");
    assert!(info["data"]["time"]["created"].is_i64(), "{info}");
    assert!(info["data"]["time"].get("completed").is_none(), "{info}");

    let (status, empty_out) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{held_id}/output"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{empty_out}");
    assert_eq!(
        empty_out["data"],
        json!({ "output": "", "cursor": 0, "size": 0, "truncated": false })
    );

    let (status, _) = call(
        &state,
        Method::DELETE,
        &format!("/api/shell/{held_id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let (status, killed) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{held_id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{killed}");
    assert_eq!(killed["data"]["status"], "killed", "{killed}");
    assert!(killed["data"]["time"]["completed"].is_i64(), "{killed}");

    // Completed job with output_path: status/exit mapped and trailing + cursor output pages work.
    let done_id = jobs
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "echo ok".to_owned(),
                cwd: harness.state.directory().to_path_buf(),
                priority: 0,
                owner_session: None,
                notify_session_id: None,
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: None,
            },
        )
        .await
        .unwrap();
    jobs.wait(&done_id, Duration::from_secs(2)).await.unwrap();

    let (status, done_info) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{done_id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{done_info}");
    assert_eq!(done_info["data"]["status"], "completed");
    assert_eq!(done_info["data"]["exit"], 0);
    assert!(done_info["data"]["time"]["completed"].is_i64());

    let (status, trailing) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{done_id}/output?limit=6"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{trailing}");
    assert_eq!(
        trailing["data"],
        json!({ "output": "abcdef", "cursor": 16, "size": 16, "truncated": true })
    );

    let (status, paged) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{done_id}/output?cursor=2&limit=4"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{paged}");
    assert_eq!(
        paged["data"],
        json!({ "output": "2345", "cursor": 6, "size": 16, "truncated": false })
    );

    // Failed job maps to status "failed" with exit code.
    let fail_id = jobs
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "fail-job".to_owned(),
                cwd: harness.state.directory().to_path_buf(),
                priority: 0,
                owner_session: None,
                notify_session_id: None,
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: None,
            },
        )
        .await
        .unwrap();
    jobs.wait(&fail_id, Duration::from_secs(2)).await.unwrap();
    let (status, fail_info) = call(
        &state,
        Method::GET,
        &format!("/api/shell/{fail_id}"),
        None,
        false,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fail_info}");
    assert_eq!(fail_info["data"]["status"], "failed");
    assert_eq!(fail_info["data"]["exit"], 2);
}
