//! `POST /api/job/deploy` HTTP contract: 201 job + `deploy_run` pending, SSE
//! `job.deploy.phase` + mission ledger, 404/409/503 mappings, budget
//! preflight, dry-run and staged/health fault scenarios.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::http::{Method, StatusCode};
use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobRunner, JobService, ResourceAvailability,
    ResourceProbe, RunnerResult, SystemClock,
};
use escape_server::AppState;
use escape_store::{DeployRunRow, NewMission, NewMissionEvent, NewSession, NewSessionTree, Store};
use escape_types::{DeployPhase, EventEnvelope, EventId, ServerInfo, ServerPaths, now_millis};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::waits_support::call;

pub(crate) struct Fixture {
    _root: TempDir,
    work: PathBuf,
    pub(crate) store: Arc<Store>,
    pub(crate) jobs: Arc<JobService>,
    state: AppState,
    pub(crate) app: axum::Router,
}

struct OkRunner;
impl JobRunner for OkRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::success() })
    }
}
struct NoopEvents;
impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

struct LowProbe;
impl ResourceProbe for LowProbe {
    fn probe(&self, _path: &Path) -> ResourceAvailability {
        ResourceAvailability {
            disk_free_bytes: Some(1024),
            ram_available_bytes: Some(1024),
        }
    }
}

pub(crate) const COPY_MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{ "id": "escape", "root": ".", "verification": [] }],
  "livePaths": ["live/**"],
  "services": [{ "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "dist/app" }]
}"#;

pub(crate) async fn new_fixture(
    manifest: Option<&str>,
    probe: Option<Arc<dyn ResourceProbe>>,
) -> Fixture {
    let root = tempfile::tempdir().expect("temp dir");
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    if let Some(manifest) = manifest {
        let dir = work.join(".escape-agent");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("workspace.json"), manifest).unwrap();
    }
    let store = Arc::new(Store::open(root.path().join("db.sqlite")).await.unwrap());
    let session = "ses_deploy_http";
    store
        .create_session_with_tree(
            NewSession {
                id: session.to_owned(),
                parent_id: None,
                project_id: "prj_http_deploy".to_owned(),
                directory: work.to_string_lossy().into_owned(),
                title: Some("deploy http".to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: now_millis(),
            },
            NewSessionTree {
                root_id: session.to_owned(),
                depth: 0,
                role: "primary".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .unwrap();
    store
        .create_mission(
            NewMission {
                id: "mis_http_deploy".to_owned(),
                root_session_id: session.to_owned(),
                parent_mission_id: None,
                status: "active".to_owned(),
                objective: "deploy http test".to_owned(),
                constraints: Vec::new(),
                capability_profile: json!({"version": 1, "grants": []}),
                budget: json!({}),
                created: now_millis(),
            },
            NewMissionEvent {
                id: EventId::new().into_inner(),
                kind: "mission.created".to_owned(),
                created: now_millis(),
                session_id: Some(session.to_owned()),
                actor_session_id: None,
                repo_root: None,
                snapshot_hash: None,
                data: json!({"rootSessionID": session, "status": "active"}),
            },
        )
        .await
        .unwrap();
    let mut jobs = JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    );
    if let Some(probe) = probe {
        jobs = jobs.with_resource_probe(probe);
    }
    let jobs = Arc::new(jobs);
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
        work.clone(),
    )
    .without_web_dist()
    .with_store(Arc::clone(&store))
    .with_jobs(Arc::clone(&jobs));
    let app = escape_server::router(state.clone());
    Fixture {
        _root: root,
        work,
        store,
        jobs,
        state,
        app,
    }
}

pub(crate) fn write(fixture: &Fixture, relative: &str, content: &str) {
    let path = fixture.work.join(relative);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).unwrap();
    }
    std::fs::write(path, content).unwrap();
}

async fn wait_job(fixture: &Fixture, id: &str) -> Job {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(job) = fixture.jobs.job(id).await
            && job.state.is_terminal()
        {
            return job;
        }
        assert!(Instant::now() < deadline, "job {id} did not finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) async fn wait_row(fixture: &Fixture, id: &str) -> DeployRunRow {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(row) = fixture.store.get_deploy_run(id).await.unwrap()
            && row.phase.is_terminal()
        {
            return row;
        }
        assert!(Instant::now() < deadline, "deploy row {id} did not finish");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn drain_deploy_events(
    rx: &mut tokio::sync::broadcast::Receiver<Arc<EventEnvelope>>,
) -> Vec<Value> {
    let mut out = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if event.kind == "job.deploy.phase" {
            out.push(event.data.clone());
        }
    }
    out
}

pub(crate) fn assert_no_nulls(value: &Value) {
    match value {
        Value::Null => panic!("wire JSON must omit optionals: {value}"),
        Value::Array(items) => items.iter().for_each(assert_no_nulls),
        Value::Object(map) => map.values().for_each(assert_no_nulls),
        _ => {}
    }
}

#[tokio::test]
async fn deploy_route_returns_201_and_emits_phases_ledger() {
    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    write(&fixture, "dist/app", "http-new");
    write(&fixture, "live/app", "http-old");
    write(&fixture, "live/app.db", "db-safe");
    let mut rx = fixture.state.bus().subscribe();
    let (status, body) = call(
        &fixture.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api", "sessionID": "ses_deploy_http", "version": "0.6.0"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let body = body.expect("body");
    assert_eq!(body["subscribed"], true);
    assert_eq!(body["job"]["kind"], "deploy");
    assert_no_nulls(&body);
    let id = body["job"]["id"].as_str().expect("job id").to_owned();
    let job = wait_job(&fixture, &id).await;
    assert!(
        matches!(job.state, escape_jobs::JobState::Succeeded { .. }),
        "{job:?}"
    );
    let row = wait_row(&fixture, &id).await;
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(row.artifact_digest.len(), 64);
    assert_eq!(
        std::fs::read_to_string(fixture.work.join("live/app")).unwrap(),
        "http-new"
    );
    assert_eq!(
        std::fs::read_to_string(fixture.work.join("live/app.db")).unwrap(),
        "db-safe"
    );
    let events = drain_deploy_events(&mut rx);
    let phases: Vec<&str> = events.iter().filter_map(|e| e["phase"].as_str()).collect();
    assert_eq!(
        phases,
        vec![
            "pending",
            "staging",
            "staged",
            "swapping",
            "verifying",
            "succeeded"
        ]
    );
    for data in &events {
        assert_eq!(data["jobID"], id.as_str());
        assert_eq!(data["serviceID"], "api");
        assert_no_nulls(data);
    }
    let ledger: Vec<Value> = fixture
        .store
        .mission_events("mis_http_deploy", 0, 100)
        .await
        .unwrap()
        .into_iter()
        .filter(|event| event.kind == "deploy.phase")
        .map(|event| event.data)
        .collect();
    let ledger_phases: Vec<&str> = ledger.iter().filter_map(|d| d["phase"].as_str()).collect();
    assert_eq!(ledger_phases, phases);
    assert_eq!(
        std::fs::read_to_string(fixture.work.join("live/app")).unwrap(),
        "http-new"
    );
}

#[tokio::test]
async fn deploy_route_409_for_unconfigured_invalid_db_and_budget() {
    let unconfigured = new_fixture(None, None).await;
    let (status, body) = call(
        &unconfigured.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ConflictError");

    let fixture = new_fixture(Some(COPY_MANIFEST), None).await;
    for body in [
        json!({"serviceID": "api", "targetPath": "live/app.db"}),
        json!({"serviceID": "api", "artifactPath": "data.db"}),
        json!({"serviceID": "api", "version": "bad version!"}),
        json!({"serviceID": "api", "recipeID": "unknown-recipe"}),
        json!({"serviceID": "api", "targetPath": "outside/app"}),
    ] {
        let (status, response) = call(
            &fixture.app,
            Method::POST,
            "/api/job/deploy",
            Some(body.clone()),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "{body:?} => {response:?}");
        assert_eq!(response.unwrap()["_tag"], "ConflictError");
    }
    assert!(fixture.jobs.jobs(None, true).await.is_empty());
    assert!(
        fixture
            .store
            .list_deploy_runs(None, 10)
            .await
            .unwrap()
            .is_empty()
    );

    let budget_manifest = r#"{
      "version": 1,
      "repos": [{ "id": "escape", "root": ".", "verification": [] }],
      "livePaths": ["live/**"],
      "services": [{ "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "dist/app" }],
      "budgets": { "diskMinFreeGb": 100, "ramMinFreeMb": 100 }
    }"#;
    let budget = new_fixture(Some(budget_manifest), Some(Arc::new(LowProbe))).await;
    write(&budget, "dist/app", "new");
    let (status, body) = call(
        &budget.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body:?}");
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ConflictError");
    assert_eq!(body["resource"], "disk");
    assert_eq!(body["available"], 1024);
    assert!(
        body["message"]
            .as_str()
            .unwrap_or("")
            .contains("budget exceeded")
    );
    assert!(budget.jobs.jobs(None, true).await.is_empty());
    assert!(
        budget
            .store
            .list_deploy_runs(None, 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn deploy_route_dry_run_and_fault_scenarios() {
    let dry = new_fixture(Some(COPY_MANIFEST), None).await;
    write(&dry, "dist/app", "dry-new");
    write(&dry, "live/app", "dry-old");
    let (status, body) = call(
        &dry.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api", "dryRun": true})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let body = body.unwrap();
    let id = body["job"]["id"].as_str().unwrap().to_owned();
    assert!(
        body["job"]["command"]
            .as_str()
            .unwrap_or("")
            .contains("--dry-run")
    );
    let job = wait_job(&dry, &id).await;
    assert!(
        matches!(job.state, escape_jobs::JobState::Succeeded { .. }),
        "{job:?}"
    );
    let row = wait_row(&dry, &id).await;
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(
        std::fs::read_to_string(dry.work.join("live/app")).unwrap(),
        "dry-old"
    );
    assert!(row.previous_target_path.is_none());

    let bad_recipe = r#"{
      "version": 1,
      "repos": [{ "id": "escape", "root": ".", "verification": [
        { "id": "bad-build", "command": "exit 7", "scope": "root" }
      ] }],
      "livePaths": ["live/**"],
      "services": [{ "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "target/release/app" }]
    }"#;
    let staged = new_fixture(Some(bad_recipe), None).await;
    write(&staged, "src.txt", "src");
    write(&staged, "live/app", "staged-old");
    let (status, body) = call(
        &staged.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api", "recipeID": "bad-build"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let id = body.unwrap()["job"]["id"].as_str().unwrap().to_owned();
    let job = wait_job(&staged, &id).await;
    match job.state {
        escape_jobs::JobState::Failed { message, .. } => {
            assert!(message.contains("deploy failed in staging"), "{message}");
        }
        other => panic!("expected failed staged job, got {other:?}"),
    }
    let row = wait_row(&staged, &id).await;
    assert_eq!(row.phase, DeployPhase::Failed);
    assert_eq!(
        std::fs::read_to_string(staged.work.join("live/app")).unwrap(),
        "staged-old"
    );

    let bad_health = r#"{
      "version": 1,
      "repos": [{ "id": "escape", "root": ".", "verification": [] }],
      "livePaths": ["live/**"],
      "services": [{
        "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "dist/app",
        "health": { "command": "exit 2", "timeoutMs": 500, "retries": 1 }
      }]
    }"#;
    let health = new_fixture(Some(bad_health), None).await;
    write(&health, "dist/app", "health-new");
    write(&health, "live/app", "health-old");
    let mut rx = health.state.bus().subscribe();
    let (status, body) = call(
        &health.app,
        Method::POST,
        "/api/job/deploy",
        Some(json!({"serviceID": "api"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body:?}");
    let id = body.unwrap()["job"]["id"].as_str().unwrap().to_owned();
    let job = wait_job(&health, &id).await;
    match job.state {
        escape_jobs::JobState::Failed { message, .. } => {
            assert!(message.contains("deploy failed in verifying"), "{message}");
            assert!(message.contains("rolled back"), "{message}");
        }
        other => panic!("expected failed health job, got {other:?}"),
    }
    let row = wait_row(&health, &id).await;
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert_eq!(
        std::fs::read_to_string(health.work.join("live/app")).unwrap(),
        "health-old"
    );
    let events = drain_deploy_events(&mut rx);
    let phases: Vec<&str> = events.iter().filter_map(|e| e["phase"].as_str()).collect();
    assert!(
        phases.ends_with(&["rolling_back", "rolled_back"]),
        "{phases:?}"
    );
}
