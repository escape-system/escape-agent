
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
