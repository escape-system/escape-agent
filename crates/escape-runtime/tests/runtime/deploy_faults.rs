//! Safe deploy failure paths: staging/staged failures leave live untouched,
//! health/hook failures roll back, rollback failure is critical, version and
//! database target validation.

use escape_jobs::{DeployRunner, RunnerResult};
use escape_runtime::job::deploy::{
    DeployExecutor, DeployPlanError, DeployRequest, resolve_deploy_plan,
};
use escape_types::DeployPhase;

use crate::deploy_support::{Fixture, fixture, sse_phases};

const BASE_MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{
    "id": "escape", "root": ".",
    "verification": []
  }],
  "livePaths": ["live/**"],
  "services": [{
    "id": "api", "repoID": "escape", "livePath": "live",
    "artifactPath": "dist/app"
  }]
}"#;

fn request(service: &str) -> DeployRequest {
    DeployRequest {
        service_id: service.to_owned(),
        ..DeployRequest::default()
    }
}

async fn run_deploy(
    fixture: &Fixture,
    request: &DeployRequest,
    id: &str,
    fail_rollback: bool,
) -> (RunnerResult, escape_store::DeployRunRow) {
    let plan = fixture.plan(request);
    let job = fixture.deploy_job(&plan, id);
    fixture.seed_pending_run(&plan, id).await;
    let executor = DeployExecutor::new(
        fixture.store.clone(),
        std::sync::Arc::new(fixture.sink.clone()),
    )
    .with_rollback_failure(fail_rollback);
    let result = executor.run(&job).await;
    let row = fixture
        .store
        .get_deploy_run(id)
        .await
        .unwrap()
        .expect("row");
    (result, row)
}

fn failure_message(result: &RunnerResult) -> String {
    assert_ne!(result.exit, 0, "expected failure");
    result.message.clone().unwrap_or_default()
}

#[tokio::test]
async fn staging_recipe_failure_leaves_live_untouched() {
    let fixture = fixture(
        r#"{
          "version": 1,
          "repos": [{
            "id": "escape", "root": ".",
            "verification": [{ "id": "bad-build", "command": "echo boom >&2; exit 7", "scope": "root" }]
          }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "target/release/app"
          }]
        }"#,
    )
    .await;
    fixture.write("live/app", "old-live");
    fixture.write("src.txt", "src");
    let mut req = request("api");
    req.recipe_id = Some("bad-build".to_owned());
    let (result, row) = run_deploy(&fixture, &req, "job_bad_recipe", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in staging"), "{message}");
    assert!(message.contains("status 7"), "{message}");
    assert_eq!(row.phase, DeployPhase::Failed);
    assert!(row.error.as_deref().unwrap_or("").contains("bad-build"));
    assert_eq!(fixture.read("live/app"), "old-live");
    assert!(row.rollback_path.is_none());
    assert_eq!(
        sse_phases(&fixture.sink),
        vec!["pending", "staging", "failed"]
    );
    assert!(
        !fixture
            .work
            .join(".escape-agent/deploy-staging/job_bad_recipe")
            .exists()
    );
}

#[tokio::test]
async fn staged_validation_rejects_empty_artifact_and_invalid_version() {
    let fixture = fixture(BASE_MANIFEST).await;
    fixture.write("dist/app", "");
    fixture.write("live/app", "live-untouched");
    let (result, row) = run_deploy(&fixture, &request("api"), "job_empty_artifact", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in staged"), "{message}");
    assert!(message.contains("empty"), "{message}");
    assert_eq!(row.phase, DeployPhase::Failed);
    assert_eq!(fixture.read("live/app"), "live-untouched");
    assert_eq!(
        sse_phases(&fixture.sink),
        vec!["pending", "staging", "staged", "failed"]
    );

    fixture.write("dist/app", "valid-content");
    let mut req = request("api");
    req.version = Some("bad version!".to_owned());
    let (result, row) = run_deploy(&fixture, &req, "job_bad_version", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in staged"), "{message}");
    assert!(message.contains("invalid deploy version"), "{message}");
    assert_eq!(row.phase, DeployPhase::Failed);
    assert_eq!(fixture.read("live/app"), "live-untouched");
}

#[tokio::test]
async fn missing_artifact_fails_in_staging() {
    let fixture = fixture(BASE_MANIFEST).await;
    fixture.write("live/app", "live-untouched");
    let (result, row) = run_deploy(&fixture, &request("api"), "job_missing_artifact", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in staging"), "{message}");
    assert!(message.contains("unavailable"), "{message}");
    assert_eq!(row.phase, DeployPhase::Failed);
    assert_eq!(fixture.read("live/app"), "live-untouched");
}

#[tokio::test]
async fn health_failure_rolls_back_live_content() {
    let fixture = fixture(
        r#"{
          "version": 1,
          "repos": [{
            "id": "escape", "root": ".",
            "verification": [{
              "id": "verify-repo",
              "command": "test -f src.txt",
              "scope": "root"
            }]
          }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/app",
            "health": { "command": "echo unhealthy >&2; exit 9", "timeoutMs": 2000, "retries": 1 }
          }]
        }"#,
    )
    .await;
    fixture.write("dist/app", "new-broken");
    fixture.write("live/app", "old-healthy");
    fixture.write("live/app.db", "db-content");
    let (result, row) = run_deploy(&fixture, &request("api"), "job_health_fail", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in verifying"), "{message}");
    assert!(message.contains("rolled back"), "{message}");
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert_eq!(fixture.read("live/app"), "old-healthy");
    assert_eq!(fixture.read("live/app.db"), "db-content");
    let phases = sse_phases(&fixture.sink);
    assert_eq!(
        phases,
        vec![
            "pending",
            "staging",
            "staged",
            "swapping",
            "verifying",
            "rolling_back",
            "rolled_back"
        ]
    );
    let backup = std::path::PathBuf::from(row.rollback_path.expect("backup recorded"));
    assert!(!backup.exists(), "backup restored into place");
    assert!(row.error.as_deref().unwrap_or("").contains("verifying"));
}

#[tokio::test]
async fn hook_start_failure_rolls_back_and_restores_old_target() {
    let fixture = fixture(
        r#"{
          "version": 1,
          "repos": [{ "id": "escape", "root": ".", "verification": [] }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/app",
            "restart": { "stop": "echo stop >> hook.log", "start": "echo start >> hook.log; exit 4" }
          }]
        }"#,
    )
    .await;
    fixture.write("dist/app", "new-hook");
    fixture.write("live/app", "old-hook");
    let (result, row) = run_deploy(&fixture, &request("api"), "job_hook_fail", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in restarting"), "{message}");
    assert!(message.contains("start hook failed"), "{message}");
    assert!(message.contains("rolled back"), "{message}");
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert_eq!(fixture.read("live/app"), "old-hook");
    let phases = sse_phases(&fixture.sink);
    assert_eq!(
        phases,
        vec![
            "pending",
            "staging",
            "staged",
            "swapping",
            "restarting",
            "rolling_back",
            "rolled_back"
        ]
    );
    assert!(fixture.read("hook.log").contains("stop"));
}

#[tokio::test]
async fn post_deploy_verification_failure_rolls_back() {
    let fixture = fixture(
        r#"{
          "version": 1,
          "repos": [{
            "id": "escape", "root": ".",
            "verification": [{ "id": "verify-fail", "command": "echo verify-broken >&2; exit 3", "scope": "root" }]
          }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/app"
          }]
        }"#,
    )
    .await;
    fixture.write("dist/app", "new-verify");
    fixture.write("live/app", "old-verify");
    let (result, row) = run_deploy(&fixture, &request("api"), "job_verify_fail", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in verifying"), "{message}");
    assert!(message.contains("verify-fail"), "{message}");
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert_eq!(fixture.read("live/app"), "old-verify");
}

#[tokio::test]
async fn rollback_failure_surfaces_rollback_failed_critical_error() {
    let fixture = fixture_failing_verify().await;
    fixture.write("dist/app", "new-rollback-fail");
    fixture.write("live/app", "old-rollback-fail");
    let plan = fixture.plan(&request("api"));
    let job = fixture.deploy_job(&plan, "job_rollback_fail");
    fixture.seed_pending_run(&plan, "job_rollback_fail").await;
    let executor = DeployExecutor::new(
        fixture.store.clone(),
        std::sync::Arc::new(fixture.sink.clone()),
    )
    .with_rollback_failure(true);
    let result = executor.run(&job).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in verifying"), "{message}");
    assert!(message.contains("rollback_failed"), "{message}");
    let row = fixture
        .store
        .get_deploy_run("job_rollback_fail")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.phase, DeployPhase::RollbackFailed);
    assert!(
        row.error
            .as_deref()
            .unwrap_or("")
            .contains("rollback failed")
    );
    assert!(row.rollback_path.is_some());
    assert_eq!(
        sse_phases(&fixture.sink).last().map(String::as_str),
        Some("rollback_failed")
    );
}

async fn fixture_failing_verify() -> Fixture {
    fixture(
        r#"{
          "version": 1,
          "repos": [{
            "id": "escape", "root": ".",
            "verification": [{ "id": "verify-fail", "command": "exit 5", "scope": "root" }]
          }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/app"
          }]
        }"#,
    )
    .await
}

#[tokio::test]
async fn database_targets_and_artifacts_are_rejected_by_plan() {
    let fixture = fixture(BASE_MANIFEST).await;
    let manifest = escape_config::load_workspace_manifest(&fixture.work).unwrap();
    for target in ["live/app.db", "live/app.db-wal", "live/app.db-shm"] {
        let mut req = request("api");
        req.target_path = Some(target.to_owned());
        match resolve_deploy_plan(&manifest, &req) {
            Err(DeployPlanError::Invalid(message)) => {
                assert!(message.contains("database/WAL/SHM"), "{message}");
            }
            other => panic!("expected database target rejection for {target}, got {other:?}"),
        }
    }
    for artifact in ["data.db", "data.db-wal", "data.db-shm", "db.sqlite"] {
        let mut req = request("api");
        req.artifact_path = Some(artifact.to_owned());
        match resolve_deploy_plan(&manifest, &req) {
            Err(DeployPlanError::Invalid(message)) => {
                assert!(message.contains("database/WAL/SHM"), "{message}");
            }
            other => panic!("expected database artifact rejection for {artifact}, got {other:?}"),
        }
    }
}

#[tokio::test]
async fn directory_swap_onto_target_containing_database_rolls_back() {
    let fixture = fixture(
        r#"{
          "version": 1,
          "repos": [{ "id": "escape", "root": ".", "verification": [] }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "web", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/web"
          }]
        }"#,
    )
    .await;
    fixture.write("dist/web/index.html", "new-web");
    fixture.write("live/web/index.html", "old-web");
    fixture.write("live/web/app.db", "db-keep");
    let mut req = request("web");
    req.target_path = Some("live/web".to_owned());
    let (result, row) = run_deploy(&fixture, &req, "job_db_dir", false).await;
    let message = failure_message(&result);
    assert!(message.contains("deploy failed in swapping"), "{message}");
    assert!(message.contains("database/WAL/SHM"), "{message}");
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert_eq!(fixture.read("live/web/index.html"), "old-web");
    assert_eq!(fixture.read("live/web/app.db"), "db-keep");
}
