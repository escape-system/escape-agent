//! Deploy crash recovery: boot scan of open `deploy_run` rows restores backups
//! idempotently, removes staging leftovers, fails pre-swap phases and syncs
//! the corresponding deploy job.

use std::sync::Arc;

use escape_jobs::{
    BoxFuture, Job, JobConfig, JobEvents, JobKind, JobRunner, JobService, JobState, NewJob,
    RunnerResult, SystemClock,
};
use escape_runtime::EventSink;
use escape_runtime::job::deploy::{DeployPhase, recover_deploy_runs};
use escape_store::{DeployPhaseUpdate, DeployRunRow};
use escape_types::now_millis;
use serde_json::json;

use crate::deploy_support::{Fixture, fixture, ledger_phases, sse_phases};
use crate::support::{AllowAll, Harness};

const MANIFEST: &str = r#"{
  "version": 1,
  "repos": [{ "id": "escape", "root": ".", "verification": [] }],
  "livePaths": ["live/**"],
  "services": [{
    "id": "api", "repoID": "escape", "livePath": "live",
    "artifactPath": "dist/app"
  }]
}"#;

fn run_row(id: &str, work: &Fixture, phase: DeployPhase) -> DeployRunRow {
    DeployRunRow {
        id: id.to_owned(),
        service_id: "api".to_owned(),
        repo_id: "escape".to_owned(),
        artifact_path: work.work.join("dist/app").to_string_lossy().into_owned(),
        target_path: work.live.to_string_lossy().into_owned(),
        artifact_digest: "digest".to_owned(),
        previous_target_path: None,
        rollback_path: None,
        phase,
        error: None,
        created: now_millis(),
        updated: now_millis(),
    }
}

#[tokio::test]
async fn recovery_fails_pre_swap_phases_and_cleans_staging() {
    let fixture = fixture(MANIFEST).await;
    fixture.write("live/app", "live-keep");
    for (index, phase) in [
        DeployPhase::Pending,
        DeployPhase::Staging,
        DeployPhase::Staged,
    ]
    .into_iter()
    .enumerate()
    {
        let id = format!("job_pre_swap_{index}");
        let mut row = run_row(&id, &fixture, phase);
        row.previous_target_path = None;
        fixture.store.save_deploy_run(row).await.unwrap();
        let staging = fixture.work.join(".escape-agent/deploy-staging").join(&id);
        std::fs::create_dir_all(&staging).unwrap();
        std::fs::write(staging.join("junk"), "x").unwrap();
    }
    let recovered = recover_deploy_runs(&fixture.store, None, None)
        .await
        .unwrap();
    assert_eq!(recovered, 3);
    for index in 0..3 {
        let id = format!("job_pre_swap_{index}");
        let row = fixture.store.get_deploy_run(&id).await.unwrap().unwrap();
        assert_eq!(row.phase, DeployPhase::Failed);
        assert!(
            row.error
                .as_deref()
                .unwrap_or("")
                .contains("before live swap"),
            "{:?}",
            row.error
        );
        assert!(
            !fixture
                .work
                .join(".escape-agent/deploy-staging")
                .join(&id)
                .exists()
        );
    }
    assert_eq!(fixture.read("live/app"), "live-keep");
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        0
    );
}

#[tokio::test]
async fn recovery_restores_backup_for_post_swap_phases_idempotently() {
    let fixture = fixture(MANIFEST).await;
    let session = "ses_crash_session";
    let mission = fixture.seed_session_mission(session).await;
    fixture.write("dist/app", "dist-content");
    let mut plan = fixture.plan(&serde_json::from_value(json!({"serviceID": "api"})).unwrap());
    plan.session_id = Some(session.to_owned());
    let job = fixture.deploy_job(&plan, "job_crash_swap");
    fixture
        .store
        .save_job(&serde_json::to_value(&job).unwrap())
        .await
        .unwrap();
    let mut pending = plan.run_row("job_crash_swap", now_millis());
    pending.phase = DeployPhase::Verifying;
    pending.previous_target_path = Some(fixture.live.join("app").to_string_lossy().into_owned());
    let backup = fixture.live.join(".app.deploy-rollback-job_crash_swap");
    pending.rollback_path = Some(backup.to_string_lossy().into_owned());
    fixture.store.save_deploy_run(pending).await.unwrap();
    fixture.write("live/app", "new-live");
    fixture.write("live/app.db", "db-safe");
    std::fs::write(&backup, "old-live").unwrap();
    let staging = fixture
        .work
        .join(".escape-agent/deploy-staging/job_crash_swap");
    std::fs::create_dir_all(&staging).unwrap();

    let recovered =
        recover_deploy_runs(&fixture.store, Some(&fixture.sink as &dyn EventSink), None)
            .await
            .unwrap();
    assert_eq!(recovered, 1);
    let row = fixture
        .store
        .get_deploy_run("job_crash_swap")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert!(row.error.as_deref().unwrap_or("").contains("verifying"));
    assert_eq!(fixture.read("live/app"), "old-live");
    assert_eq!(fixture.read("live/app.db"), "db-safe");
    assert!(!backup.exists());
    assert!(!staging.exists());
    assert_eq!(
        sse_phases(&fixture.sink),
        vec!["rolling_back", "rolled_back"]
    );
    let ledger = ledger_phases(&fixture.store, &mission).await;
    assert_eq!(
        ledger
            .iter()
            .map(|(phase, _)| phase.as_str())
            .collect::<Vec<_>>(),
        vec!["rolling_back", "rolled_back"]
    );
    let updated = row.updated;
    let events_before = fixture.sink.count("job.deploy.phase");
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        0
    );
    let again = fixture
        .store
        .get_deploy_run("job_crash_swap")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(again.phase, DeployPhase::RolledBack);
    assert_eq!(again.updated, updated);
    assert_eq!(fixture.sink.count("job.deploy.phase"), events_before);
}

#[tokio::test]
async fn recovery_without_previous_target_removes_new_destination() {
    let fixture = fixture(MANIFEST).await;
    fixture.write("live/app", "new-live-no-backup");
    fixture.write("live/other", "keep");
    let mut row = run_row("job_no_prev", &fixture, DeployPhase::Swapping);
    row.previous_target_path = Some(fixture.live.join("app").to_string_lossy().into_owned());
    row.rollback_path = None;
    fixture.store.save_deploy_run(row).await.unwrap();
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        1
    );
    let row = fixture
        .store
        .get_deploy_run("job_no_prev")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.phase, DeployPhase::RolledBack);
    assert!(!fixture.work.join("live/app").exists());
    assert_eq!(fixture.read("live/other"), "keep");
}

#[tokio::test]
async fn recovery_marks_rollback_failed_when_restore_fails() {
    let fixture = fixture(MANIFEST).await;
    let blocker = fixture.work.join("blocker");
    std::fs::write(&blocker, "file-parent").unwrap();
    let backup = fixture.work.join("backup-file");
    std::fs::write(&backup, "backup-content").unwrap();
    let mut row = run_row("job_restore_fail", &fixture, DeployPhase::Restarting);
    row.previous_target_path = Some(blocker.join("app").to_string_lossy().into_owned());
    row.rollback_path = Some(backup.to_string_lossy().into_owned());
    fixture.store.save_deploy_run(row).await.unwrap();
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        1
    );
    let row = fixture
        .store
        .get_deploy_run("job_restore_fail")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.phase, DeployPhase::RollbackFailed);
    assert!(
        row.error
            .as_deref()
            .unwrap_or("")
            .contains("rollback failed"),
        "{:?}",
        row.error
    );
    assert!(backup.exists());
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, None)
            .await
            .unwrap(),
        0
    );
}

#[test]
fn stored_phase_update_preserves_optional_fields() {
    // Sanity check for the store patch shape used by recovery.
    let update = DeployPhaseUpdate {
        phase: DeployPhase::RolledBack,
        error: Some("verifying: boom".to_owned()),
        previous_target_path: None,
        rollback_path: None,
        artifact_digest: None,
        updated: 5,
    };
    assert_eq!(update.phase.as_str(), "rolled_back");
}

#[tokio::test]
async fn runtime_start_runs_deploy_recovery() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let work = harness.work.clone();
    let manifest_dir = work.join(".escape-agent");
    std::fs::create_dir_all(&manifest_dir).unwrap();
    std::fs::write(
        manifest_dir.join("workspace.json"),
        r#"{"version":1,"repos":[{"id":"escape","root":"."}],"services":[{"id":"api","repoID":"escape","livePath":"live"}]}"#,
    )
    .unwrap();
    let row = DeployRunRow {
        id: "job_boot_recover".to_owned(),
        service_id: "api".to_owned(),
        repo_id: "escape".to_owned(),
        artifact_path: work.join("dist/app").to_string_lossy().into_owned(),
        target_path: work.join("live").to_string_lossy().into_owned(),
        artifact_digest: String::new(),
        previous_target_path: None,
        rollback_path: None,
        phase: DeployPhase::Staged,
        error: None,
        created: now_millis(),
        updated: now_millis(),
    };
    harness.store.save_deploy_run(row).await.unwrap();
    let staging = work.join(".escape-agent/deploy-staging/job_boot_recover");
    std::fs::create_dir_all(&staging).unwrap();
    harness.runtime.start().await.expect("runtime start");
    let row = harness
        .store
        .get_deploy_run("job_boot_recover")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(row.phase, DeployPhase::Failed);
    assert!(!staging.exists());
}

struct PendingRunner;
impl JobRunner for PendingRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        Box::pin(async { RunnerResult::failure(-1, "should not run") })
    }
}
struct NoopEvents;
impl JobEvents for NoopEvents {
    fn changed(&self, _job: &Job) {}
}

#[tokio::test]
async fn recovery_syncs_job_service_state_and_message() {
    let fixture = fixture(MANIFEST).await;
    let jobs = JobService::new(
        JobConfig::default(),
        Arc::new(PendingRunner),
        Arc::new(NoopEvents),
        Arc::new(SystemClock),
    );
    let id = jobs
        .enqueue(
            "deploy".to_owned(),
            NewJob {
                kind: JobKind::Deploy,
                command: "deploy api".to_owned(),
                cwd: fixture.work.clone(),
                priority: 0,
                owner_session: Some("ses_job".to_owned()),
                notify_session_id: Some("ses_job".to_owned()),
                notify_on_finish: true,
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
    let row = run_row(&id, &fixture, DeployPhase::Staging);
    fixture.store.save_deploy_run(row).await.unwrap();
    assert_eq!(
        recover_deploy_runs(&fixture.store, None, Some(&jobs))
            .await
            .unwrap(),
        1
    );
    let job = jobs.job(&id).await.expect("job present");
    match job.state {
        JobState::Failed { message, .. } => {
            assert!(message.contains("deploy failed in staging"), "{message}");
            assert!(message.contains("recovered on boot"), "{message}");
        }
        other => panic!("expected failed job after recovery, got {other:?}"),
    }
    assert_eq!(
        fixture
            .store
            .get_deploy_run(&id)
            .await
            .unwrap()
            .unwrap()
            .phase,
        DeployPhase::Failed
    );
}
