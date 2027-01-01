//! `GET /api/job/deploy` and `GET /api/job/deploy/{id}` history read contracts:
//! empty list, persisted run projection without nulls, optional field omission,
//! `serviceID`/`phase`/`limit` filtering and clamping, `400`/`404`/`503` errors.

use std::path::Path;

use axum::http::{Method, StatusCode};
use escape_server::AppState;
use escape_store::DeployRunRow;
use escape_types::{DeployPhase, ServerInfo, ServerPaths};
use serde_json::{Value, json};

use crate::deploy_routes::{COPY_MANIFEST, assert_no_nulls, new_fixture, wait_row, write};
use crate::waits_support::call;

fn no_store_app(directory: &Path) -> axum::Router {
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
        directory.to_path_buf(),
    )
    .without_web_dist();
    escape_server::router(state)
}

fn seed_row(id: &str, service_id: &str, phase: DeployPhase, created: i64) -> DeployRunRow {
    DeployRunRow {
        id: id.to_owned(),
        service_id: service_id.to_owned(),
        repo_id: "escape".to_owned(),
        artifact_path: "dist/app".to_owned(),
        target_path: "live".to_owned(),
        artifact_digest: if phase == DeployPhase::Pending {
            String::new()
        } else {
            "a".repeat(64)
        },
        previous_target_path: None,
        rollback_path: None,
        phase,
        error: if phase == DeployPhase::Failed {
            Some("build failed".to_owned())
        } else {
            None
        },
        created,
        updated: created + 10,
    }
}

fn run_ids(body: &Value) -> Vec<&str> {
    body["runs"]
        .as_array()
        .expect("runs array")
        .iter()
        .map(|run| run["jobID"].as_str().expect("jobID"))
        .collect()
}

#[tokio::test]
async fn deploy_history_lists_empty_and_returns_persisted_run_without_nulls() {
    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    let (status, empty) = call(&fixture.app, Method::GET, "/api/job/deploy", None).await;
    assert_eq!(status, StatusCode::OK, "{empty:?}");
    let empty = empty.expect("empty body");
    assert_eq!(empty, json!({ "runs": [] }));

    write(&fixture, "dist/app", "history-new");
    write(&fixture, "live/app", "history-old");
    let (status, created) = call(
        &fixture.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({ "serviceID": "api", "sessionID": "ses_deploy_http" })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created:?}");
    let id = created.expect("created")["job"]["id"]
        .as_str()
        .expect("job id")
        .to_owned();
    let row = wait_row(&fixture, &id).await;
    assert_eq!(row.phase, DeployPhase::Succeeded);

    let (status, list_body) = call(&fixture.app, Method::GET, "/api/job/deploy", None).await;
    assert_eq!(status, StatusCode::OK, "{list_body:?}");
    let list_body = list_body.expect("list body");
    assert_no_nulls(&list_body);
    let runs = list_body["runs"].as_array().expect("runs array");
    assert_eq!(runs.len(), 1);
    let run = &runs[0];
    assert_eq!(run["jobID"], id.as_str());
    assert_eq!(run["serviceID"], "api");
    assert_eq!(run["repoID"], "escape");
    assert_eq!(run["phase"], "succeeded");
    assert_eq!(run["artifactDigest"].as_str().map(str::len), Some(64));
    assert!(run.get("error").is_none(), "error must be omitted: {run}");
    assert!(run["created"].is_i64());
    assert!(run["updated"].is_i64());

    let detail_path = format!("/api/job/deploy/{id}");
    let (status, detail_body) = call(&fixture.app, Method::GET, &detail_path, None).await;
    assert_eq!(status, StatusCode::OK, "{detail_body:?}");
    let detail_body = detail_body.expect("detail body");
    assert_no_nulls(&detail_body);
    assert_eq!(detail_body["run"], *run);
}

#[tokio::test]
async fn deploy_history_omits_optional_fields_on_pending_run() {
    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    let row = seed_row("job_pending_omit", "api", DeployPhase::Pending, 1_000);
    fixture.store.save_deploy_run(row).await.unwrap();

    let (status, body) = call(
        &fixture.app,
        Method::GET,
        "/api/job/deploy/job_pending_omit",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body:?}");
    let body = body.expect("body");
    assert_no_nulls(&body);
    let run = body["run"].as_object().expect("run object");
    assert_eq!(run["jobID"], "job_pending_omit");
    assert_eq!(run["serviceID"], "api");
    assert_eq!(run["phase"], "pending");
    for omitted in [
        "artifactDigest",
        "previousTargetPath",
        "rollbackPath",
        "error",
    ] {
        assert!(
            !run.contains_key(omitted),
            "expected {omitted} to be omitted: {run:?}"
        );
    }
}

#[tokio::test]
async fn deploy_history_filters_by_service_phase_and_limit() {
    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    let seeded = [
        ("job_rb_old", "api", DeployPhase::RolledBack, 1_000),
        ("job_worker_fail", "worker", DeployPhase::Failed, 1_001),
        ("job_api_ok_1", "api", DeployPhase::Succeeded, 1_002),
        ("job_worker_ok", "worker", DeployPhase::Succeeded, 1_003),
    ];
    for (id, service_id, phase, created) in seeded {
        fixture
            .store
            .save_deploy_run(seed_row(id, service_id, phase, created))
            .await
            .unwrap();
    }
    for index in 0..101_i64 {
        let id = format!("job_bulk_{index:03}");
        let service_id = if index % 2 == 0 { "api" } else { "worker" };
        fixture
            .store
            .save_deploy_run(seed_row(
                &id,
                service_id,
                DeployPhase::Succeeded,
                2_000 + index,
            ))
            .await
            .unwrap();
    }

    let (status, default_body) = call(&fixture.app, Method::GET, "/api/job/deploy", None).await;
    assert_eq!(status, StatusCode::OK, "{default_body:?}");
    let default_body = default_body.expect("default body");
    assert_no_nulls(&default_body);
    let default_runs = default_body["runs"].as_array().expect("runs array");
    assert_eq!(default_runs.len(), 20);
    assert_eq!(default_runs[0]["jobID"], "job_bulk_100");

    let (status, clamped_max) =
        call(&fixture.app, Method::GET, "/api/job/deploy?limit=500", None).await;
    assert_eq!(status, StatusCode::OK, "{clamped_max:?}");
    assert_eq!(
        clamped_max.expect("max")["runs"].as_array().unwrap().len(),
        100
    );

    let (status, clamped_min) =
        call(&fixture.app, Method::GET, "/api/job/deploy?limit=0", None).await;
    assert_eq!(status, StatusCode::OK, "{clamped_min:?}");
    assert_eq!(run_ids(&clamped_min.expect("min")), vec!["job_bulk_100"]);

    let (status, limited) = call(
        &fixture.app,
        Method::GET,
        "/api/job/deploy?serviceID=api&limit=2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{limited:?}");
    let limited = limited.expect("limited");
    assert!(
        limited["runs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|run| run["serviceID"] == "api")
    );
    assert_eq!(run_ids(&limited), vec!["job_bulk_100", "job_bulk_098"]);

    let (status, rolled_back) = call(
        &fixture.app,
        Method::GET,
        "/api/job/deploy?phase=rolled_back&limit=2",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{rolled_back:?}");
    assert_eq!(run_ids(&rolled_back.expect("rb")), vec!["job_rb_old"]);

    let (status, worker_failed) = call(
        &fixture.app,
        Method::GET,
        "/api/job/deploy?serviceID=worker&phase=failed",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{worker_failed:?}");
    let worker_failed = worker_failed.expect("worker failed");
    assert_no_nulls(&worker_failed);
    assert_eq!(run_ids(&worker_failed), vec!["job_worker_fail"]);
    assert_eq!(worker_failed["runs"][0]["error"], "build failed");

    for invalid_query in [
        "/api/job/deploy?phase=bogus",
        "/api/job/deploy?phase=rolling-back",
        "/api/job/deploy?phase=SUCCEEDED",
        "/api/job/deploy?limit=abc",
    ] {
        let (status, body) = call(&fixture.app, Method::GET, invalid_query, None).await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "{invalid_query} => {body:?}"
        );
        assert_eq!(body.expect("error")["_tag"], "SchemaError");
    }
}

#[tokio::test]
async fn deploy_history_returns_404_for_unknown_id_and_503_without_store() {
    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    let (status, body) = call(
        &fixture.app,
        Method::GET,
        "/api/job/deploy/job_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    let body = body.expect("not found");
    assert_eq!(body["_tag"], "DeployRunNotFoundError");
    assert_eq!(body["jobID"], "job_missing");

    let temp = tempfile::tempdir().expect("temp dir");
    let app = no_store_app(temp.path());
    for path in ["/api/job/deploy", "/api/job/deploy/job_any"] {
        let (status, body) = call(&app, Method::GET, path, None).await;
        assert_eq!(
            status,
            StatusCode::SERVICE_UNAVAILABLE,
            "{path} => {body:?}"
        );
        assert_eq!(body.expect("503")["_tag"], "ServiceUnavailableError");
    }
}
