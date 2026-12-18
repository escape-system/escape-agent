use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode};
use escape_jobs::{
    BoxFuture, Clock, JobConfig, JobEvents, JobKind, JobRunner, JobService, NewJob, RunnerResult,
};
use escape_server::{AppState, router};
use escape_store::Store;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

#[derive(Debug, Default)]
struct TestClock(std::sync::atomic::AtomicI64);

impl Clock for TestClock {
    fn now_ms(&self) -> i64 {
        self.0.fetch_add(10, std::sync::atomic::Ordering::SeqCst) + 1_000
    }
    fn mono_ms(&self) -> i64 {
        self.now_ms()
    }
}

#[derive(Debug, Default)]
struct NoEvents;

impl JobEvents for NoEvents {
    fn changed(&self, _job: &escape_jobs::Job) {}
}

struct FastRunner;

impl JobRunner for FastRunner {
    fn run<'a>(&'a self, _job: &'a escape_jobs::Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

async fn call(app: &axum::Router, method: Method, uri: &str) -> (StatusCode, Value) {
    let req = Request::builder()
        .method(method)
        .uri(uri)
        .body(Body::empty())
        .unwrap();
    let res = app.clone().oneshot(req).await.unwrap();
    let status = res.status();
    let bytes = to_bytes(res.into_body(), usize::MAX).await.unwrap();
    let body = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, body)
}

#[tokio::test]
async fn job_cleanup_route_clears_finished_jobs_and_legacy_tickets() {
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    store
        .save_lane_ticket(&json!({
            "id": "tkt_1225",
            "lane": "cargo:/repo",
            "command": "cargo check",
            "cwd": "/repo",
            "priority": 0,
            "state": { "state": "succeeded", "exit": 0 },
            "queuedMs": 100,
            "finishedMs": 200
        }))
        .await
        .unwrap();

    let jobs = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(FastRunner),
        Arc::new(NoEvents),
        Arc::new(TestClock::default()),
    ));
    let id = jobs
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "cargo test".to_owned(),
                cwd: std::path::PathBuf::from("."),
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
    let _ = jobs
        .wait(&id, std::time::Duration::from_secs(2))
        .await
        .unwrap();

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
        .with_store(Arc::clone(&store))
        .with_jobs(jobs),
    );

    let (status, body) = call(&app, Method::GET, "/api/job").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["jobs"].as_array().unwrap().is_empty());
    assert_eq!(body["terminalCount"], 1);

    let (status, cleaned) = call(&app, Method::POST, "/api/job/cleanup").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(cleaned["memoryCleared"], 1);
    assert_eq!(cleaned["storeCleared"], 1);

    let (status, after) = call(&app, Method::GET, "/api/job?include_terminal=true").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(after["terminalCount"], 0);
    assert!(after["jobs"].as_array().unwrap().is_empty());
    assert!(store.lane_tickets_all().await.unwrap().is_empty());
}
