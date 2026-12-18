//! Scenario 7: safe deploy fault paths on the real `DeployExecutor` fixtures.

use escape_config::load_workspace_manifest;
use escape_runtime::EventSink;
use escape_runtime::job::deploy::{recover_deploy_runs, resolve_deploy_plan};
use escape_store::DeployRunRow;
use escape_types::{DeployPhase, now_millis};
use serde_json::Value;

use crate::deploy_fixture::{BASE_MANIFEST, Fixture, assert_failed, request};
use crate::support::path;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn staging_and_health_failures_leave_live_and_db_sidecars_untouched() {
    // Staging/build recipe failure leaves live files and DB sidecars untouched.
    let staged = Fixture::new(
        r#"{
          "version": 1,
          "repos": [{
            "id": "escape", "root": ".",
            "verification": [{ "id": "bad-build", "command": "echo boom >&2; exit 7", "scope": "root" }]
          }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "target/release/app"
          }]
        }"#,
    )
    .await;
    staged.write("src.txt", "src");
    staged.write("live/app", "staged-old");
    staged.write("live/data.sqlite", "sqlite-content");
    staged.write("live/data.sqlite-wal", "wal-content");
    staged.write("live/data.sqlite-shm", "shm-content");
    let mtimes = [
        staged.mtime("live/data.sqlite"),
        staged.mtime("live/data.sqlite-wal"),
        staged.mtime("live/data.sqlite-shm"),
    ];
    let mut req = request("api");
    req.recipe_id = Some("bad-build".to_owned());
    let (result, row, phases) = staged.run(&req, "job_fault_staging").await;
    assert_failed(&result, "deploy failed in staging");
    assert_eq!(row.phase, DeployPhase::Failed);
    assert_eq!(phases, vec!["pending", "staging", "failed"]);
    assert_eq!(staged.read("live/app"), "staged-old");
    assert_eq!(staged.read("live/data.sqlite"), "sqlite-content");
    assert_eq!(staged.read("live/data.sqlite-wal"), "wal-content");
    assert_eq!(staged.read("live/data.sqlite-shm"), "shm-content");
    assert_eq!(
        [
            staged.mtime("live/data.sqlite"),
            staged.mtime("live/data.sqlite-wal"),
            staged.mtime("live/data.sqlite-shm"),
        ],
        mtimes,
        "DB sidecar mtimes changed on staging failure"
    );
    assert!(
        !staged
            .work
            .join(".escape-agent/deploy-staging/job_fault_staging")
            .exists()
    );

    // Health gate failure after swap: rolling_back -> rolled_back restores old live.
    let health = Fixture::new(
        r#"{
          "version": 1,
          "repos": [{ "id": "escape", "root": ".", "verification": [] }],
          "livePaths": ["live/**"],
          "services": [{
            "id": "api", "repoID": "escape", "livePath": "live", "artifactPath": "dist/app",
            "health": { "command": "exit 9", "timeoutMs": 500, "retries": 1 }
          }]
        }"#,
    )
    .await;
    health.write("dist/app", "health-new");
    health.write("live/app", "health-old");
    health.write("live/data.sqlite", "sqlite-health");
    health.write("live/data.sqlite-wal", "wal-health");
    health.write("live/data.sqlite-shm", "shm-health");
    let mtimes = [
        health.mtime("live/data.sqlite"),
        health.mtime("live/data.sqlite-wal"),
        health.mtime("live/data.sqlite-shm"),
    ];
    let (result, row, phases) = health.run(&request("api"), "job_fault_health").await;
    assert_failed(&result, "deploy failed in verifying");
    assert!(result.message.unwrap_or_default().contains("rolled back"));
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert!(
        phases.ends_with(&["rolling_back".to_owned(), "rolled_back".to_owned()]),
        "{phases:?}"
    );
    assert_eq!(health.read("live/app"), "health-old");
    assert_eq!(health.read("live/data.sqlite"), "sqlite-health");
    assert_eq!(health.read("live/data.sqlite-wal"), "wal-health");
    assert_eq!(health.read("live/data.sqlite-shm"), "shm-health");
    assert_eq!(
        [
            health.mtime("live/data.sqlite"),
            health.mtime("live/data.sqlite-wal"),
            health.mtime("live/data.sqlite-shm"),
        ],
        mtimes,
        "DB sidecar mtimes changed across swap/rollback"
    );
}

#[tokio::test]
async fn dry_run_and_db_target_rejection() {
    let fixture = Fixture::new(BASE_MANIFEST).await;
    fixture.write("dist/app", "dry-new");
    fixture.write("live/app", "dry-old");
    fixture.write("live/data.sqlite", "dry-sqlite");
    fixture.write("live/data.sqlite-wal", "dry-wal");
    let sqlite_mtime = fixture.mtime("live/data.sqlite");
    let wal_mtime = fixture.mtime("live/data.sqlite-wal");
    let mut req = request("api");
    req.dry_run = Some(true);
    let (result, row, phases) = fixture.run(&req, "job_fault_dry").await;
    assert_eq!(result.exit, 0, "{:?}", result.message);
    assert_eq!(row.phase, DeployPhase::Succeeded);
    assert_eq!(
        phases,
        vec!["pending", "staging", "staged", "verifying", "succeeded"]
    );
    assert!(row.previous_target_path.is_none());
    assert!(row.rollback_path.is_none());
    assert_eq!(fixture.read("live/app"), "dry-old");
    assert_eq!(fixture.read("live/data.sqlite"), "dry-sqlite");
    assert_eq!(fixture.mtime("live/data.sqlite"), sqlite_mtime);
    assert_eq!(fixture.mtime("live/data.sqlite-wal"), wal_mtime);

    // DB / WAL / SHM targets and artifacts are rejected at plan resolution.
    for (label, mutate) in [
        ("target db", "target_db"),
        ("target wal", "target_wal"),
        ("target shm", "target_shm"),
        ("artifact db", "artifact_db"),
    ] {
        let mut bad = request("api");
        match mutate {
            "target_db" => bad.target_path = Some("live/app.db".to_owned()),
            "target_wal" => bad.target_path = Some("live/data.sqlite-wal".to_owned()),
            "target_shm" => bad.target_path = Some("live/data.sqlite-shm".to_owned()),
            _ => bad.artifact_path = Some("dist/app.db".to_owned()),
        }
        let manifest = load_workspace_manifest(&fixture.work).expect("manifest");
        assert!(
            resolve_deploy_plan(&manifest, &bad).is_err(),
            "{label} must be rejected"
        );
    }
    let _: Option<Value> = None;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn crash_after_swap_recovers_rolled_back_idempotently() {
    let fixture = Fixture::new(BASE_MANIFEST).await;
    fixture.write("live/data.sqlite", "crash-sqlite");
    fixture.write("live/data.sqlite-wal", "crash-wal");
    fixture.write("live/data.sqlite-shm", "crash-shm");
    let mtimes = [
        fixture.mtime("live/data.sqlite"),
        fixture.mtime("live/data.sqlite-wal"),
        fixture.mtime("live/data.sqlite-shm"),
    ];
    let live_app = fixture.work.join("live/app");
    for (index, phase) in [DeployPhase::Swapping, DeployPhase::Verifying]
        .into_iter()
        .enumerate()
    {
        let id = format!("job_fault_crash_{index}");
        fixture.write("live/app", "new-after-swap");
        let backup = fixture.work.join(format!("live/.app.deploy-rollback-{id}"));
        std::fs::write(&backup, "old-before-swap").expect("backup");
        let staging = fixture.work.join(".escape-agent/deploy-staging").join(&id);
        std::fs::create_dir_all(&staging).expect("staging");
        std::fs::write(staging.join("junk"), "x").expect("staging file");
        fixture
            .store
            .save_deploy_run(DeployRunRow {
                id: id.clone(),
                service_id: "api".to_owned(),
                repo_id: "escape".to_owned(),
                artifact_path: path(&fixture.work.join("dist/app")),
                target_path: path(&live_app),
                artifact_digest: "digest".to_owned(),
                previous_target_path: Some(path(&live_app)),
                rollback_path: Some(path(&backup)),
                phase,
                error: None,
                created: now_millis(),
                updated: now_millis(),
            })
            .await
            .expect("seed open deploy_run");
        let recovered =
            recover_deploy_runs(&fixture.store, Some(&fixture.sink as &dyn EventSink), None)
                .await
                .expect("recover");
        assert_eq!(recovered, 1, "one open run recovered for {phase:?}");
        let row = fixture
            .store
            .get_deploy_run(&id)
            .await
            .expect("row query")
            .expect("row");
        assert_eq!(row.phase, DeployPhase::RolledBack, "{row:?}");
        assert!(
            row.error
                .as_deref()
                .unwrap_or_default()
                .contains(match phase {
                    DeployPhase::Swapping => "swapping",
                    DeployPhase::Verifying => "verifying",
                    _ => panic!("unexpected phase"),
                }),
            "{row:?}"
        );
        assert_eq!(fixture.read("live/app"), "old-before-swap");
        assert!(!backup.exists(), "backup restored and removed");
        assert!(!staging.exists(), "staging cleaned");
        let updated = row.updated;
        assert_eq!(
            recover_deploy_runs(&fixture.store, None, None)
                .await
                .expect("second recovery"),
            0
        );
        let again = fixture
            .store
            .get_deploy_run(&id)
            .await
            .expect("row query")
            .expect("row");
        assert_eq!(again.phase, DeployPhase::RolledBack);
        assert_eq!(again.updated, updated, "recovery is idempotent");
    }
    let phases: Vec<String> = fixture
        .sink
        .data("job.deploy.phase")
        .into_iter()
        .filter_map(|data| data["phase"].as_str().map(str::to_owned))
        .collect();
    assert!(
        phases
            .chunks(2)
            .all(|pair| pair == ["rolling_back", "rolled_back"]),
        "{phases:?}"
    );
    assert_eq!(fixture.read("live/data.sqlite"), "crash-sqlite");
    assert_eq!(fixture.read("live/data.sqlite-wal"), "crash-wal");
    assert_eq!(fixture.read("live/data.sqlite-shm"), "crash-shm");
    assert_eq!(
        [
            fixture.mtime("live/data.sqlite"),
            fixture.mtime("live/data.sqlite-wal"),
            fixture.mtime("live/data.sqlite-shm"),
        ],
        mtimes,
        "DB sidecar mtimes changed during crash recovery"
    );
}
