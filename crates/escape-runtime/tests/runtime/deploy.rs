//! Safe deploy executor success paths: copy mode file/dir swap, recipe build
//! with hooks and verification, dry run, digest/ledger/SSE phases and live DB
//! protection.

#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::time::SystemTime;

use escape_jobs::{DeployRunner, RunnerResult};
use escape_runtime::job::deploy::{DeployExecutor, DeployRequest, recover_deploy_runs};
use escape_types::DeployPhase;

use crate::deploy_support::{
    Fixture, assert_no_nulls, fixture, ledger_phases, sse_phases, write_manifest,
};

const COPY_MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{ "id": "escape", "root": ".", "verification": [] }],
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
) -> (RunnerResult, escape_store::DeployRunRow) {
    let plan = fixture.plan(request);
    let job = fixture.deploy_job(&plan, id);
    fixture.seed_pending_run(&plan, id).await;
    let executor = DeployExecutor::new(
        fixture.store.clone(),
        std::sync::Arc::new(fixture.sink.clone()),
    );
    let result = executor.run(&job).await;
    let row = fixture
        .store
        .get_deploy_run(id)
        .await
        .expect("row read")
        .expect("row exists");
    (result, row)
}

#[tokio::test]
async fn copy_file_deploy_swaps_backup_and_emits_phases() {
    let fixture = fixture(COPY_MANIFEST).await;
    fixture.write("dist/app", "new-binary-v2");
    fixture.write("live/app", "old-binary-v1");
    fixture.write("live/app.db", "db-content");
    fixture.write("live/app.db-wal", "wal-content");
    fixture.write("live/app.db-shm", "shm-content");
    let db_paths = ["live/app.db", "live/app.db-wal", "live/app.db-shm"];
    let before: Vec<(String, SystemTime)> = db_paths
        .iter()
        .map(|path| (fixture.read(path), modified(&fixture, path)))
        .collect();
    let session = "ses_deploy_copy";
    let mission = fixture.seed_session_mission(session).await;
    let mut req = request("api");
    req.session_id = Some(session.to_owned());
    let (result, row) = run_deploy(&fixture, &req, "job_deploy_copy").await;
    assert_eq!(result.exit, 0, "{result:?}");
    assert_eq!(fixture.read("live/app"), "new-binary-v2");
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(row.artifact_digest.len(), 64, "sha256 hex digest");
    assert_eq!(
        row.previous_target_path.as_deref(),
        Some(
            fixture
                .work
                .join("live")
                .join("app")
                .to_string_lossy()
                .as_ref()
        )
    );
    let backup = std::path::PathBuf::from(row.rollback_path.clone().expect("backup retained"));
    assert!(backup.exists(), "backup retained on success");
    assert_eq!(std::fs::read_to_string(&backup).unwrap(), "old-binary-v1");
    assert!(row.error.is_none());
    for (index, path) in db_paths.iter().enumerate() {
        assert_eq!(fixture.read(path), before[index].0);
        assert_eq!(
            modified(&fixture, path),
            before[index].1,
            "db mtime untouched"
        );
    }
    let phases = sse_phases(&fixture.sink);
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
    let ledger = ledger_phases(&fixture.store, &mission).await;
    let ledger_phase_names: Vec<String> = ledger.iter().map(|(phase, _)| phase.clone()).collect();
    assert_eq!(ledger_phase_names, phases);
    for (_, data) in &ledger {
        assert_eq!(data["jobID"], "job_deploy_copy");
        assert_eq!(data["serviceID"], "api");
        assert_no_nulls(data);
    }
    for data in fixture.sink.data("job.deploy.phase") {
        assert_no_nulls(&data);
        assert!(data.get("error").is_none(), "success phase omits error");
    }
    assert!(
        !fixture
            .work
            .join(".escape-agent/deploy-staging/job_deploy_copy")
            .exists()
    );
}

#[tokio::test]
async fn copy_directory_deploy_replaces_tree_with_backup() {
    let fixture = fixture(COPY_MANIFEST).await;
    write_manifest(
        &fixture.work,
        r#"{
          "version": 1,
          "repos": [{ "id": "escape", "root": ".", "verification": [] }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "web", "repoID": "escape", "livePath": "live/web",
            "artifactPath": "dist/web"
          }]
        }"#,
    );
    fixture.write("dist/web/index.html", "new-web");
    fixture.write("dist/web/assets/app.js", "js");
    fixture.write("dist/web/data.db", "should-not-copy");
    fixture.write("live/web/index.html", "old-web");
    fixture.write("live/web-old.txt", "sibling");
    let (result, row) = run_deploy(&fixture, &request("web"), "job_deploy_dir").await;
    assert_eq!(result.exit, 0, "{result:?}");
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(fixture.read("live/web/index.html"), "new-web");
    assert_eq!(fixture.read("live/web/assets/app.js"), "js");
    assert!(!fixture.work.join("live/web/data.db").exists());
    assert_eq!(fixture.read("live/web-old.txt"), "sibling");
    let backup = std::path::PathBuf::from(row.rollback_path.expect("backup"));
    assert_eq!(
        std::fs::read_to_string(backup.join("index.html")).unwrap(),
        "old-web"
    );
}

#[cfg(unix)]
const RECIPE_MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{
    "id": "escape", "root": ".",
    "verification": [
      {
        "id": "build-app",
        "command": "test ! -e .git && test ! -e target && test ! -e live && test ! -e protected && test ! -e leak && test ! -e data.db && mkdir -p target/release && cp src.txt target/release/app && echo built > built.flag",
        "scope": "root"
      },
      {
        "id": "verify-repo",
        "command": "test -f src.txt && echo verified > verify-ran.txt",
        "scope": "root"
      }
    ]
  }],
  "protectedPaths": ["protected/**"],
  "livePaths": ["live/**"],
  "services": [{
    "id": "api", "repoID": "escape", "livePath": "live",
    "artifactPath": "target/release/app",
    "restart": { "stop": "echo stop >> hooks.log", "start": "echo start >> hooks.log" }
  }]
}"#;

// POSIX shell recipe syntax; Windows deploy commands run under PowerShell/cmd
// (platform selection and tree teardown are covered by unit tests in
// `job::deploy::process`).
#[cfg(unix)]
#[tokio::test]
async fn recipe_deploy_copies_excludes_runs_hooks_and_verifies() {
    let fixture = fixture(RECIPE_MANIFEST).await;
    fixture.write("src.txt", "recipe-built-binary");
    fixture.write("live/app", "old-recipe-binary");
    fixture.write(".git/config", "git");
    fixture.write("target/old", "old target");
    fixture.write("protected/secret.pem", "secret");
    fixture.write("live/old.txt", "old live");
    fixture.write("data.db", "db");
    fixture.write("data.db-wal", "wal");
    let outside = fixture.root.path().join("outside.txt");
    std::fs::write(&outside, "outside").unwrap();
    symlink(&outside, fixture.work.join("leak")).expect("symlink");
    let mut req = request("api");
    req.recipe_id = Some("build-app".to_owned());
    let (result, row) = run_deploy(&fixture, &req, "job_deploy_recipe").await;
    assert_eq!(result.exit, 0, "{result:?}");
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(fixture.read("live/app"), "recipe-built-binary");
    assert!(fixture.work.join("hooks.log").exists());
    let hooks = fixture.read("hooks.log");
    assert!(hooks.contains("stop") && hooks.contains("start"), "{hooks}");
    assert!(fixture.read("verify-ran.txt").starts_with("verified"));
    assert!(
        !fixture.work.join("built.flag").exists(),
        "recipe ran in staging copy"
    );
    assert!(
        !fixture.work.join("target/release").exists(),
        "real repo target untouched"
    );
    assert_eq!(fixture.read("target/old"), "old target");
    assert!(
        !fixture
            .work
            .join(".escape-agent/deploy-staging/job_deploy_recipe")
            .exists()
    );
    let phases = sse_phases(&fixture.sink);
    assert_eq!(
        phases,
        vec![
            "pending",
            "staging",
            "staged",
            "swapping",
            "restarting",
            "verifying",
            "succeeded"
        ]
    );
}

// POSIX `>>` recipe semantics; skipped on Windows where the deploy shell is
// PowerShell/cmd (see `job::deploy::process` unit tests).
#[cfg(unix)]
#[tokio::test]
async fn dry_run_stages_verifies_without_swapping_live() {
    let fixture = fixture(
        r#"{
          "version": 1,
          "repos": [{
            "id": "escape", "root": ".",
            "verification": [{
              "id": "verify-repo",
              "command": "echo verified >> dry-run.log",
              "scope": "root"
            }]
          }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/app"
          }]
        }"#,
    )
    .await;
    fixture.write("dist/app", "dry-new");
    fixture.write("live/app", "live-old");
    let mut req = request("api");
    req.dry_run = Some(true);
    let plan = fixture.plan(&req);
    let job = fixture.deploy_job(&plan, "job_deploy_dry");
    assert!(job.command.contains("--dry-run"), "{}", job.command);
    assert!(job.label.as_deref().unwrap_or("").contains("dry run"));
    fixture.seed_pending_run(&plan, "job_deploy_dry").await;
    let executor = DeployExecutor::new(
        fixture.store.clone(),
        std::sync::Arc::new(fixture.sink.clone()),
    );
    let result = executor.run(&job).await;
    assert_eq!(result.exit, 0, "{result:?}");
    let row = fixture
        .store
        .get_deploy_run("job_deploy_dry")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(fixture.read("live/app"), "live-old");
    assert!(row.previous_target_path.is_none());
    assert!(row.rollback_path.is_none());
    assert_eq!(
        sse_phases(&fixture.sink),
        vec!["pending", "staging", "staged", "verifying", "succeeded"]
    );
    assert!(fixture.read("dry-run.log").contains("verified"));
    assert!(
        !fixture
            .work
            .join(".escape-agent/deploy-staging/job_deploy_dry")
            .exists()
    );
}

#[tokio::test]
async fn health_url_gate_passes_against_local_listener() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0_u8; 512];
            let _ = stream.read(&mut buf).await;
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await;
        }
    });
    let manifest = format!(
        r#"{{
          "version": 1,
          "repos": [{{ "id": "escape", "root": ".", "verification": [] }}],
          "livePaths": ["live/**"],
          "services": [{{
            "id": "api", "repoID": "escape", "livePath": "live",
            "artifactPath": "dist/app",
            "health": {{ "url": "http://{addr}/health", "timeoutMs": 2000, "retries": 1 }}
          }}]
        }}"#
    );
    let fixture = fixture(&manifest).await;
    fixture.write("dist/app", "healthy-new");
    fixture.write("live/app", "healthy-old");
    let (result, row) = run_deploy(&fixture, &request("api"), "job_deploy_health_url").await;
    assert_eq!(result.exit, 0, "{result:?}");
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(fixture.read("live/app"), "healthy-new");
    server.await.expect("server task");
}

#[tokio::test]
async fn recovery_cleans_leftover_staging_for_terminal_rows() {
    let fixture = fixture(COPY_MANIFEST).await;
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        0
    );
    let plan = fixture.plan(&request("api"));
    let row = plan.run_row("job_stage_cleanup", escape_types::now_millis());
    fixture.store.save_deploy_run(row).await.unwrap();
    let staging = fixture
        .work
        .join(".escape-agent/deploy-staging/job_stage_cleanup");
    std::fs::create_dir_all(&staging).unwrap();
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        1
    );
    assert!(!staging.exists());
}

fn modified(fixture: &Fixture, relative: &str) -> SystemTime {
    std::fs::metadata(fixture.work.join(relative))
        .expect("metadata")
        .modified()
        .expect("modified")
}
