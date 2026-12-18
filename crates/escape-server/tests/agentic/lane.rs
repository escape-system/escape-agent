use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_server::{AppState, router};
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::support::{call, harness};

#[tokio::test]
async fn lane_reports_unattached_service() {
    let harness = harness().await;
    let (status, body) = call(&harness.app, Method::GET, "/api/experimental/lane", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ServiceUnavailableError");
    assert_eq!(body["message"], "job service not attached");
}

#[derive(Debug, Default)]
struct LaneTestClock(std::sync::atomic::AtomicI64);

impl escape_jobs::Clock for LaneTestClock {
    fn now_ms(&self) -> i64 {
        self.0.fetch_add(10, std::sync::atomic::Ordering::SeqCst) + 1_000
    }
    fn mono_ms(&self) -> i64 {
        self.now_ms()
    }
}

#[derive(Debug, Default)]
struct NoLaneEvents;

impl escape_jobs::JobEvents for NoLaneEvents {
    fn changed(&self, _job: &escape_jobs::Job) {}
}

struct ImmediateLaneRunner;

impl escape_jobs::JobRunner for ImmediateLaneRunner {
    fn run<'a>(
        &'a self,
        _job: &'a escape_jobs::Job,
    ) -> escape_jobs::BoxFuture<'a, escape_jobs::RunnerResult> {
        Box::pin(async { escape_jobs::RunnerResult::success() })
    }
}

#[tokio::test]
async fn job_and_lane_routes_return_conveyor_status_and_control() {
    use escape_jobs::{JobConfig, JobKind, JobService, NewJob};
    use std::path::PathBuf;

    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let jobs = Arc::new(JobService::new(
        JobConfig::default().with_lane("cargo:test", 2),
        Arc::new(ImmediateLaneRunner),
        Arc::new(NoLaneEvents),
        Arc::new(LaneTestClock::default()),
    ));
    let id = jobs
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "cargo test -p escape-jobs".to_owned(),
                cwd: PathBuf::from("."),
                priority: 0,
                owner_session: Some("ses_lane".to_owned()),
                notify_session_id: Some("ses_lane".to_owned()),
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: Some("unit".to_owned()),
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: None,
            },
        )
        .await
        .expect("enqueue");
    let _ = jobs
        .wait(&id, std::time::Duration::from_secs(2))
        .await
        .expect("wait");

    let app = router(
        AppState::new(
            ServerInfo {
                version: "0.0.0-test".to_owned(),
                pid: 4242,
                hostname: None,
                urls: vec![],
                paths: ServerPaths {
                    tmp: std::env::temp_dir().to_string_lossy().into_owned(),
                },
                capabilities: None,
            },
            None,
            db.path().to_path_buf(),
        )
        .with_store(store)
        .with_jobs(jobs),
    );

    let (status, body) = call(&app, Method::GET, "/api/job?include_terminal=true", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let jobs_body = body.unwrap()["jobs"]
        .as_array()
        .expect("jobs array")
        .clone();
    assert!(jobs_body.iter().any(|j| j["id"] == id));

    assert_conveyor_mutations(&app).await;
    assert_legacy_lane_status(&app, &id).await;
}

async fn assert_conveyor_mutations(app: &axum::Router) {
    let (status, body) = call(
        app,
        Method::POST,
        "/api/job",
        Some(json!({ "command": "echo first", "hold": true })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let first_id = body.unwrap()["job"]["id"]
        .as_str()
        .expect("first id")
        .to_owned();
    let (status, body) = call(
        app,
        Method::POST,
        "/api/job",
        Some(json!({ "command": "echo second", "hold": true })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let second_id = body.unwrap()["job"]["id"]
        .as_str()
        .expect("second id")
        .to_owned();
    let (status, body) = call(
        app,
        Method::POST,
        "/api/job/merge",
        Some(json!({ "jobIDs": [first_id, second_id], "hold": true })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let merged_id = body.unwrap()["job"]["id"]
        .as_str()
        .expect("merged id")
        .to_owned();
    let (status, body) = call(
        app,
        Method::POST,
        &format!("/api/job/{merged_id}/release"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let (status, body) = call(
        app,
        Method::POST,
        "/api/job/restart",
        Some(
            json!({ "sessionID": "ses_lane", "reason": "upgrade", "resumePrompt": "back online" }),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    assert_eq!(body.unwrap()["status"], "restarting");
}

async fn assert_legacy_lane_status(app: &axum::Router, id: &str) {
    let (status, body) = call(app, Method::GET, "/api/experimental/lane", None).await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.unwrap();
    let rows = body["data"].as_array().expect("data array");
    assert!(
        rows.iter()
            .any(|row| row["lane"] == "cargo:test" && row["concurrency"] == 2),
        "{rows:?}"
    );
    let default_tickets = body["tickets"].as_array().expect("tickets array");
    assert!(
        !default_tickets.iter().any(|ticket| ticket["id"] == id),
        "default excludes finished tickets: {body}"
    );
    let (status, filtered) = call(
        app,
        Method::GET,
        "/api/experimental/lane?lane=cargo:test",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{filtered:?}");
    assert!(
        filtered.unwrap()["tickets"]
            .as_array()
            .expect("filtered tickets array")
            .is_empty(),
        "lane filter excludes finished tickets"
    );

    let (status, body) = call(
        app,
        Method::GET,
        "/api/experimental/lane?include_terminal=true",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let tickets = body.unwrap()["tickets"]
        .as_array()
        .expect("tickets array")
        .clone();
    assert!(
        tickets
            .iter()
            .any(|ticket| ticket["id"] == id && ticket["lane"] == "cargo:test"),
        "{tickets:?}"
    );
}
