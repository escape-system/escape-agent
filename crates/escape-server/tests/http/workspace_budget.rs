//! HTTP error mapping for `JobError::BudgetExceeded` -> structured 409 without
//! enqueueing a job (`docs/33-jobs.md` §5.4).

use std::sync::Arc;

use axum::http::{Method, StatusCode};
use escape_config::WorkspaceBudgets;
use escape_jobs::{Job, JobConfig, JobEvents, JobRunner, JobService, RunnerResult, SystemClock};
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use futures_util::future::BoxFuture;
use serde_json::json;

use crate::waits_support::call;

struct NoopRunner;

impl JobRunner for NoopRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}

struct NoopEvents;

impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

fn app_with_budgeted_jobs() -> (axum::Router, Arc<JobService>) {
    let jobs = Arc::new(
        JobService::new(
            JobConfig::default(),
            Arc::new(NoopRunner),
            Arc::new(NoopEvents),
            Arc::new(SystemClock),
        )
        .with_budgets(WorkspaceBudgets {
            max_parallel_heavy_jobs: Some(0),
            ..WorkspaceBudgets::default()
        }),
    );
    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        std::env::temp_dir(),
    )
    .without_web_dist()
    .with_jobs(Arc::clone(&jobs));
    (escape_server::router(state), jobs)
}

#[tokio::test]
async fn job_budget_exceeded_maps_to_409_and_enqueues_nothing() {
    let (app, jobs) = app_with_budgeted_jobs();
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/job",
        Some(json!({
            "lane": "cargo:/tmp/escape-workspace",
            "command": "cargo test",
            "sessionID": "ses_budget_test"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    let body = body.expect("error body");
    assert_eq!(body["_tag"], "ConflictError");
    assert_eq!(body["resource"], "maxParallelHeavyJobs");
    assert_eq!(body["required"], 1);
    assert_eq!(body["available"], 0);
    assert!(
        body["message"]
            .as_str()
            .unwrap_or_default()
            .contains("budget exceeded"),
        "{body:?}"
    );
    assert!(
        jobs.jobs(None, true).await.is_empty(),
        "refused preflight must not enqueue a job"
    );
}
