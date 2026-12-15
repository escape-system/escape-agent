//! Scenario tests for the experimental agentic routes: context boxes, goals,
//! observer audit, subagent tree/messages and the lane 503.

use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use oc_server::{AppState, router};
use oc_store::{NewRepair, NewSession, Store};
use oc_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::{Value, json};
use tower::ServiceExt;

struct Harness {
    _db: tempfile::TempDir,
    app: axum::Router,
    store: Arc<Store>,
    root: String,
    child: String,
}

async fn harness() -> Harness {
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let directory = db.path().to_string_lossy().into_owned();
    let root = "ses_root".to_owned();
    let child = "ses_child".to_owned();
    for (id, parent) in [(root.as_str(), None), (child.as_str(), Some(root.as_str()))] {
        store
            .create_session(NewSession {
                id: id.to_owned(),
                parent_id: parent.map(str::to_owned),
                project_id: "prj_test".to_owned(),
                directory: directory.clone(),
                title: Some(format!("session {id}")),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: now_millis(),
            })
            .await
            .unwrap();
    }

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
        db.path().to_path_buf(),
    )
    .with_store(Arc::clone(&store));
    let app = router(state);

    Harness {
        _db: db,
        app,
        store,
        root,
        child,
    }
}

async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    (status, value)
}

fn data(value: Option<Value>) -> Value {
    value.expect("body")["data"].clone()
}

#[tokio::test]
async fn boxes_crud_search_and_errors() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "tooling",
            "description": "Package manager choice",
            "content": "Use pnpm for installs",
            "tags": ["tooling"],
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "write failed: {body:?}");
    let item = data(body);
    let id = item["id"].as_str().unwrap().to_owned();
    assert!(id.starts_with("box_"));
    assert_eq!(item["scope"], "project");
    assert_eq!(item["projectID"], "prj_test");
    assert_eq!(item["description"], "Package manager choice");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/boxes?scope=project&sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(data(body).as_array().unwrap().len(), 1);

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/boxes?scope=project&sessionID=ses_root&query=pnpm",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "search failed: {body:?}");
    let hits = data(body);
    let hit = &hits.as_array().unwrap()[0];
    assert_eq!(hit["id"], id.as_str());
    assert_eq!(hit["content"], "Use pnpm for installs");

    let (status, _) = call(
        &harness.app,
        Method::DELETE,
        &format!("/api/experimental/boxes/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(
        &harness.app,
        Method::DELETE,
        &format!("/api/experimental/boxes/{id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "second delete: {body:?}");
}

#[tokio::test]
async fn boxes_reject_invalid_description_secret_and_oversized_content() {
    let harness = harness().await;

    // Missing description on project scope rejected.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "no-desc",
            "content": "missing description"
        })),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::BAD_REQUEST,
        "missing description: {body:?}"
    );

    // Credential secrets rejected on project scope.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "secret-leak",
            "description": "Leaked token",
            "content": "api_key=abc123"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "secret: {body:?}");

    let long = "x".repeat(oc_store::MAX_BOX_CHARS + 1);
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/boxes",
        Some(json!({
            "sessionID": harness.root,
            "scope": "project",
            "key": "too-long",
            "description": "Too long",
            "content": long
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "too long: {body:?}");
}

#[tokio::test]
async fn boxes_route_is_503_without_store() {
    let db = tempfile::tempdir().unwrap();
    let app = router(AppState::new(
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
    ));
    let (status, body) = call(&app, Method::GET, "/api/experimental/boxes", None).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ServiceUnavailableError");
}

#[tokio::test]
async fn goal_set_get_patch_history_conflicts() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "Ship the HTTP surface",
            "criteria": ["tests pass"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set failed: {body:?}");
    let goal = data(body);
    let first = goal["id"].as_str().unwrap().to_owned();
    assert!(first.starts_with("gol_"));
    assert_eq!(goal["status"], "active");
    assert_eq!(goal["criteria"][0], "tests pass");
    assert_eq!(goal["model"], "test/alpha");
    // The wire carries integers, never null: one criterion, none satisfied yet.
    assert!(goal["done"].is_i64(), "done must be an integer: {goal:?}");
    assert!(goal["total"].is_i64(), "total must be an integer: {goal:?}");
    assert_eq!(goal["done"], json!(0));
    assert_eq!(goal["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/goal?sessionID=ses_child",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let fetched = data(body);
    assert_eq!(fetched["id"], first.as_str());
    assert!(
        fetched["done"].is_i64(),
        "done must be an integer: {fetched:?}"
    );
    assert!(
        fetched["total"].is_i64(),
        "total must be an integer: {fetched:?}"
    );
    assert_eq!(fetched["done"], json!(0));
    assert_eq!(fetched["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first}"),
        Some(json!({"status": "done", "rounds": 2})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch failed: {body:?}");
    let patched = data(body);
    assert_eq!(patched["status"], "done");
    assert_eq!(patched["rounds"], 2);
    // Accepting the goal is the only way a criterion counts as done.
    assert_eq!(patched["done"], json!(1));
    assert_eq!(patched["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::GET,
        &format!("/api/experimental/goal?sessionID={}", harness.root),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let accepted = data(body);
    assert_eq!(accepted["id"], first.as_str());
    assert_eq!(accepted["done"], json!(1));
    assert_eq!(accepted["total"], json!(1));

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/goal/history?sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    // The history projection derives `done`/`total` from the same row.
    let history = data(body);
    let rows = history.as_array().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["done"], json!(1));
    assert_eq!(rows[0]["total"], json!(1));

    let (status, _) = call(
        &harness.app,
        Method::PATCH,
        "/api/experimental/goal/gol_missing",
        Some(json!({"status": "paused"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/goal?sessionID=ses_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, _) = call(&harness.app, Method::GET, "/api/experimental/goal", None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn goal_conflicts_on_reactivation_and_active_root() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "First goal",
            "criteria": ["done"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "set failed: {body:?}");
    let first = data(body)["id"].as_str().unwrap().to_owned();
    let (status, body) = call(
        &harness.app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first}"),
        Some(json!({"status": "done"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "patch failed: {body:?}");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "Second goal",
            "criteria": ["done"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "second set failed: {body:?}");
    let second = data(body)["id"].as_str().unwrap().to_owned();
    assert!(second.starts_with("gol_"));
    assert_ne!(second, first);

    let (status, body) = call(
        &harness.app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first}"),
        Some(json!({"status": "active"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "reactivation: {body:?}");
    assert_eq!(body.unwrap()["_tag"], "ConflictError");

    // The second goal is still active; another active goal must conflict.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": harness.root,
            "objective": "Third goal",
            "criteria": []
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "active conflict: {body:?}");
}

#[tokio::test]
async fn observer_audit_keeps_durable_repairs_without_engine() {
    let harness = harness().await;
    harness
        .store
        .record_repair(NewRepair {
            id: "obr_test".to_owned(),
            root_id: harness.root.clone(),
            target_id: "tool_1".to_owned(),
            kind: "retry_tool".to_owned(),
            reason: "the tool failed".to_owned(),
            args_hash: "hash".to_owned(),
            attempt: 1,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/observer?sessionID=ses_root",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let audit = data(body);
    assert_eq!(audit["enabled"], false);
    assert_eq!(audit["repairs"].as_array().unwrap().len(), 1);
    assert!(audit.get("budget").is_none());

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/observer/repairs?sessionID=ses_root&limit=5",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let repairs = data(body);
    assert_eq!(repairs.as_array().unwrap().len(), 1);
    assert_eq!(repairs[0]["id"], "obr_test");

    let (status, _) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/observer?sessionID=ses_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn subagent_tree_and_peer_message() {
    let harness = harness().await;
    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/subagent/tree?sessionID=ses_child",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree failed: {body:?}");
    let tree = data(body);
    assert_eq!(tree["root"], "ses_root");
    let nodes = tree["nodes"].as_array().unwrap();
    assert_eq!(nodes.len(), 2);
    assert_eq!(nodes[0]["id"], "ses_root");
    assert!(nodes[0].get("parentID").is_none());
    assert_eq!(nodes[0]["childCount"], 1);
    assert_eq!(nodes[1]["id"], "ses_child");
    assert_eq!(nodes[1]["parentID"], "ses_root");
    assert_eq!(nodes[1]["depth"], 1);
    assert_eq!(nodes[1]["agent"], "engineer");
    assert_eq!(nodes[1]["model"], "test/alpha");

    let (status, _) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/subagent/tree?sessionID=ses_missing",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/subagent/ses_child/message",
        Some(json!({"text": "check the tests", "delivery": "queue"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "message failed: {body:?}");
    let item = data(body);
    assert!(item["id"].as_str().unwrap().starts_with("msg_"));
    assert_eq!(item["sessionID"], "ses_child");
    assert_eq!(item["type"], "synthetic");
    assert_eq!(item["payload"]["text"], "check the tests");
    assert_eq!(item["payload"]["peer"], true);
    assert_eq!(item["delivery"], "queue");

    let inbox = harness.store.list_inbox(&harness.child).await.unwrap();
    assert_eq!(inbox.len(), 1);
    assert_eq!(inbox[0]["id"], item["id"]);

    // The route writes a wire-valid inbox item: `Session.Inbox.Item` only has
    // user/synthetic/compaction/move, so a client decoder cannot drop it.
    for queued in &inbox {
        let kind = queued["type"].as_str().unwrap();
        assert!(
            matches!(kind, "user" | "synthetic" | "compaction" | "move"),
            "off-wire inbox kind {kind:?}: {queued}"
        );
    }

    let (status, _) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/subagent/ses_missing/message",
        Some(json!({"text": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    // Steering delivery atomically writes both the inbox row and the synthetic peer transcript row.
    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/subagent/ses_child/message",
        Some(json!({"text": "focus on clippy first", "delivery": "steer"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "steer message failed: {body:?}");
    let steered = data(body);
    let steer_id = steered["id"].as_str().unwrap();
    assert_eq!(steered["delivery"], "steer");
    assert_eq!(steered["type"], "synthetic");

    let inbox = harness.store.list_inbox(&harness.child).await.unwrap();
    assert!(
        inbox
            .iter()
            .any(|row| row["id"] == steer_id && row["delivery"] == "steer")
    );

    let transcript_row = harness
        .store
        .get_message(&harness.child, steer_id)
        .await
        .unwrap()
        .expect("steer message must materialize into child transcript immediately");
    assert_eq!(transcript_row["type"], "synthetic");
    assert_eq!(transcript_row["text"], "focus on clippy first");
    assert_eq!(transcript_row["peer"], true);
    assert_eq!(transcript_row["metadata"]["source"], "peer");
    assert_eq!(transcript_row["metadata"]["from"], "user");
}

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

impl oc_jobs::Clock for LaneTestClock {
    fn now_ms(&self) -> i64 {
        self.0.fetch_add(10, std::sync::atomic::Ordering::SeqCst) + 1_000
    }
    fn mono_ms(&self) -> i64 {
        self.now_ms()
    }
}

#[derive(Debug, Default)]
struct NoLaneEvents;

impl oc_jobs::JobEvents for NoLaneEvents {
    fn changed(&self, _job: &oc_jobs::Job) {}
}

struct ImmediateLaneRunner;

impl oc_jobs::JobRunner for ImmediateLaneRunner {
    fn run<'a>(&'a self, _job: &'a oc_jobs::Job) -> oc_jobs::BoxFuture<'a, oc_jobs::RunnerResult> {
        Box::pin(async { oc_jobs::RunnerResult::success() })
    }
}

#[tokio::test]
async fn job_and_lane_routes_return_conveyor_status_and_control() {
    use oc_jobs::{JobConfig, JobKind, JobService, NewJob};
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
                command: "cargo test -p oc-jobs".to_owned(),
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

#[tokio::test]
async fn observer_check_requires_runtime_and_known_session() {
    let harness = harness().await;

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/observer/check",
        Some(json!({ "sessionID": harness.root })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");

    let (status, body) = call(
        &harness.app,
        Method::POST,
        "/api/experimental/observer/check",
        Some(json!({ "sessionID": "ses_missing" })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "SessionNotFoundError");
}

#[tokio::test]
async fn observer_check_without_observer_is_503() {
    use oc_config::{ConfigService, LoadOptions};
    use oc_llm::{Catalog, LlmClient, SharedLlmClient};
    use oc_runtime::{Runtime, RuntimeConfig};
    use oc_server::{BusSink, PermissionBroker};
    use oc_tools::ToolRegistry;

    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let session = "ses_observer";
    store
        .create_session(NewSession {
            id: session.to_owned(),
            parent_id: None,
            project_id: "prj_observer".to_owned(),
            directory: db.path().to_string_lossy().into_owned(),
            title: Some("observer check".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let home = db.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(db.path())
                .with_env("HOME", home.to_string_lossy().into_owned())
                .with_env("USERPROFILE", home.to_string_lossy().into_owned())
                .with_env(
                    "XDG_CONFIG_HOME",
                    db.path().join("config").to_string_lossy().into_owned(),
                )
                .with_env(
                    "ProgramData",
                    db.path().join("programdata").to_string_lossy().into_owned(),
                )
                .with_env(
                    "OPENCODE_CONFIG",
                    db.path()
                        .join("missing.json")
                        .to_string_lossy()
                        .into_owned(),
                )
                .with_env("OPENCODE_CONFIG_CONTENT", "{}"),
        )
        .expect("config loads"),
    );
    let catalog = Arc::new(Catalog::from_snapshot("{}").expect("catalog"));
    let state = AppState::new(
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
    .with_config(Arc::clone(&config))
    .with_catalog(Arc::clone(&catalog));

    let broker = Arc::new(PermissionBroker::from_state(&state));
    let sink = Arc::new(BusSink::from_state(&state));
    let runtime = Arc::new(Runtime::new_with_model_client(
        RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::clone(&config),
            catalog: Arc::new(oc_llm::CatalogCell::from_arc(Arc::clone(&catalog))),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink,
            permissions: broker.clone(),
        },
        Arc::new(NoopModel),
    ));
    let app = router(
        state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/observer/check",
        Some(json!({ "sessionID": session })),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ServiceUnavailableError");
}

/// Never called by the observer-check route; it only satisfies [`RuntimeConfig`].
struct NoopModel;

impl oc_runtime::ModelClient for NoopModel {
    fn stream(
        &self,
        _request: oc_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<oc_llm::LlmStream, oc_llm::LlmError>> {
        Box::pin(async {
            Ok(futures_util::StreamExt::boxed(
                futures_util::stream::empty::<oc_llm::LlmEvent>(),
            ))
        })
    }
}

#[tokio::test]
async fn subagent_tree_includes_peer_coordinator() {
    let harness = harness().await;
    harness
        .store
        .create_session_with_tree(
            oc_store::NewSession {
                id: "ses_org".to_owned(),
                parent_id: None,
                project_id: "prj_test".to_owned(),
                directory: "/tmp/one".to_owned(),
                title: Some("Organizer".to_owned()),
                agent: Some("organizer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: Some(json!({"peerID": harness.root})),
                permissions: None,
                time_created: now_millis(),
            },
            oc_store::NewSessionTree {
                root_id: harness.root.clone(),
                depth: 0,
                role: "coordinator".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("peer organizer");

    harness
        .store
        .create_session_with_tree(
            oc_store::NewSession {
                id: "ses_worker".to_owned(),
                parent_id: Some(harness.root.clone()),
                project_id: "prj_test".to_owned(),
                directory: "/tmp/one".to_owned(),
                title: Some("Worker".to_owned()),
                agent: Some("general".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: Some(json!({"coordinatorID": "ses_org"})),
                permissions: None,
                time_created: now_millis() + 10,
            },
            oc_store::NewSessionTree {
                root_id: harness.root.clone(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: false,
            },
        )
        .await
        .expect("worker");

    let (status, body) = call(
        &harness.app,
        Method::GET,
        "/api/experimental/subagent/tree?sessionID=ses_org",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree failed: {body:?}");
    let tree = data(body);
    assert_eq!(tree["root"], harness.root);
    let nodes = tree["nodes"].as_array().unwrap();
    let org_idx = nodes
        .iter()
        .position(|n| n["id"] == "ses_org")
        .expect("organizer node in tree");
    let worker_idx = nodes
        .iter()
        .position(|n| n["id"] == "ses_worker")
        .expect("worker node in tree");
    assert!(
        org_idx < worker_idx,
        "peer organizer should precede child workers beneath root: {nodes:?}"
    );
    let org = &nodes[org_idx];
    assert!(org.get("parentID").is_none());
    assert_eq!(org["peerID"], harness.root);
    assert_eq!(org["depth"], 0);
    assert_eq!(org["role"], "coordinator");
}

async fn runtime_app(root: &str) -> (tempfile::TempDir, axum::Router) {
    use oc_config::{ConfigService, LoadOptions};
    use oc_llm::{Catalog, LlmClient, SharedLlmClient};
    use oc_runtime::{Runtime, RuntimeConfig};
    use oc_server::{BusSink, PermissionBroker};
    use oc_tools::ToolRegistry;

    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    store
        .create_session(NewSession {
            id: root.to_owned(),
            parent_id: None,
            project_id: "prj_reopen".to_owned(),
            directory: db.path().to_string_lossy().into_owned(),
            title: Some("HTTP Reopen".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let home = db.path().join("home");
    std::fs::create_dir_all(&home).unwrap();
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(db.path())
                .with_env("HOME", home.to_string_lossy().into_owned())
                .with_env("USERPROFILE", home.to_string_lossy().into_owned())
                .with_env(
                    "XDG_CONFIG_HOME",
                    db.path().join("config").to_string_lossy().into_owned(),
                )
                .with_env(
                    "ProgramData",
                    db.path().join("programdata").to_string_lossy().into_owned(),
                )
                .with_env(
                    "OPENCODE_CONFIG",
                    db.path()
                        .join("missing.json")
                        .to_string_lossy()
                        .into_owned(),
                )
                .with_env("OPENCODE_CONFIG_CONTENT", "{}"),
        )
        .expect("config loads"),
    );
    let catalog = Arc::new(Catalog::from_snapshot("{}").expect("catalog"));
    let state = AppState::new(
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
    .with_config(Arc::clone(&config))
    .with_catalog(Arc::clone(&catalog));

    let broker = Arc::new(PermissionBroker::from_state(&state));
    let sink = Arc::new(BusSink::from_state(&state));
    let runtime = Arc::new(Runtime::new_with_model_client(
        RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::clone(&config),
            catalog: Arc::new(oc_llm::CatalogCell::from_arc(Arc::clone(&catalog))),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink,
            permissions: broker.clone(),
        },
        Arc::new(NoopModel),
    ));
    let app = router(
        state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );
    (db, app)
}

#[tokio::test]
async fn subagent_tree_reports_runtime_fields_and_followup_prompt_reopens_done_goal() {
    let root = "ses_http_reopen";
    let (_db, app) = runtime_app(root).await;

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/subagent/tree?sessionID={root}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree failed: {body:?}");
    let tree = data(body);
    assert!(tree.get("treeBusy").is_none());
    assert!(tree.get("waitingUser").is_none());
    assert!(tree.get("retries").is_none());
    assert!(tree.get("jobs").is_none());

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/goal",
        Some(json!({
            "sessionID": root,
            "objective": "Finish full verification",
            "criteria": ["gates pass"]
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "create goal failed: {body:?}");
    let first_goal = data(body)["id"].as_str().unwrap().to_owned();

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first_goal}"),
        Some(json!({ "status": "blocked" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "block goal failed: {body:?}");

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/subagent/tree?sessionID={root}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "tree waitingUser failed: {body:?}");
    assert_eq!(data(body)["waitingUser"], json!(true));

    let (status, body) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first_goal}"),
        Some(json!({ "status": "done" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "complete goal failed: {body:?}");

    // Explicit reactivation via PATCH remains rejected with 409 Conflict.
    let (status, _) = call(
        &app,
        Method::PATCH,
        &format!("/api/experimental/goal/{first_goal}"),
        Some(json!({ "status": "active" })),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Continuation user prompt automatically opens a new active goal epoch.
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{root}/prompt"),
        Some(json!({ "text": "Devam et lütfen" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(
        &app,
        Method::GET,
        &format!("/api/experimental/goal?sessionID={root}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "get reopened goal failed: {body:?}");
    let reopened = data(body);
    assert_eq!(reopened["status"], "active");
    assert_ne!(reopened["id"], first_goal);
}
