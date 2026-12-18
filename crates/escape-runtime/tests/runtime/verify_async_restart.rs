//! Boot reattachment of async verification watchers across restart/kill -9
//! (`docs/34-mission-runtime.md` §5.3.2).

use std::sync::Arc;
use std::time::Duration;

use escape_jobs::{Job, JobKind, JobState};
use escape_store::NewEvent;
use escape_types::payload::{EventPayload, VerificationQueued};
use escape_types::{EventId, VerificationId, VerifyScope, now_millis};
use serde_json::{Value, json};

use crate::support::*;
use crate::verify_async_support::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn restart_reattaches_queued_verification_and_records_once() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("verification restart"))
        .await
        .expect("active mission");
    let repo = harness.work.to_string_lossy().into_owned();
    let now = now_millis();
    let verification_id = VerificationId::from_wire("ver_restart_async");
    let job_id = "job_30";
    let metadata = json!({
        "verification": {
            "repoRoot": repo,
            "snapshotHash": "sha256:restart",
            "scope": "root",
            "recipeID": "verify-unit",
            "id": verification_id.as_str(),
            "timeoutMs": 1_800_000,
            "command": "echo restart verify",
            "managed": true
        }
    });
    let job = Job {
        id: job_id.to_owned(),
        kind: JobKind::Command,
        lane: "default".to_owned(),
        command: "echo restart verify".to_owned(),
        cwd: harness.work.clone(),
        priority: 0,
        owner_session: Some(harness.session.clone()),
        notify_session_id: Some(harness.session.clone()),
        notify_on_finish: false,
        prompt: None,
        reason: Some("verification recipe verify-unit".to_owned()),
        label: Some("verify:verify-unit".to_owned()),
        state: JobState::Queued,
        depends_on: Vec::new(),
        parent_job_id: None,
        merged_into: None,
        merged_from: Vec::new(),
        schedule: None,
        run_count: 0,
        queued_ms: now - 100,
        started_ms: None,
        finished_ms: None,
        output_path: None,
        tree_rev: None,
        subscribers: Vec::new(),
        metadata: Some(metadata),
    };
    harness
        .store
        .save_job(&serde_json::to_value(&job).expect("job json"))
        .await
        .expect("save queued verification job");
    let queued = VerificationQueued {
        session_id: harness.session.clone(),
        id: verification_id.clone(),
        repo_root: repo.clone(),
        snapshot_hash: "sha256:restart".to_owned(),
        scope: VerifyScope::Root,
        paths: None,
        recipe_id: Some("verify-unit".to_owned()),
        job_id: Some(job_id.to_owned()),
    };
    harness
        .store
        .append_event(NewEvent {
            id: EventId::new().as_str().to_owned(),
            aggregate_id: harness.session.clone(),
            kind: VerificationQueued::TYPE.to_owned(),
            data: queued.data(),
            durable: true,
            version: 1,
            created: now,
        })
        .await
        .expect("seed queued verification event");

    let service = restored_service(Arc::clone(&harness.store), Arc::new(OkRunner)).await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    runtime.start().await.expect("start runtime");

    wait_until("restored verification row passed", || async {
        let rows = harness
            .store
            .list_verifications(Some(&repo), Some("sha256:restart"), None, 10)
            .await
            .unwrap_or_default();
        rows.iter()
            .any(|row| row.id == "ver_restart_async" && row.status == "passed")
    })
    .await;
    let rows = harness
        .store
        .list_verifications(Some(&repo), Some("sha256:restart"), None, 10)
        .await
        .expect("rows");
    let row = rows
        .iter()
        .find(|row| row.id == "ver_restart_async")
        .expect("reconciled row");
    assert_eq!(row.source, "recipe");
    assert_eq!(row.recipe_id.as_deref(), Some("verify-unit"));
    assert_eq!(row.job_id.as_deref(), Some(job_id));
    assert_eq!(row.exit_code, Some(0));
    assert_eq!(
        row.command, "echo restart verify",
        "watcher recovered the recipe command from job metadata"
    );
    assert_eq!(row.mission_id.as_deref(), Some(mission.id.as_str()));

    let events = harness
        .store
        .events_after(&harness.session, 0, 1000)
        .await
        .expect("events");
    let started: Vec<Value> = events
        .iter()
        .filter(|event| {
            event.kind == "verification.started" && event.data["id"] == "ver_restart_async"
        })
        .map(|event| event.data.clone())
        .collect();
    let recorded: Vec<Value> = events
        .iter()
        .filter(|event| {
            event.kind == "verification.recorded" && event.data["id"] == "ver_restart_async"
        })
        .map(|event| event.data.clone())
        .collect();
    assert_eq!(started.len(), 1, "exactly one started event: {started:?}");
    assert_eq!(
        recorded.len(),
        1,
        "exactly one recorded event: {recorded:?}"
    );
    assert_eq!(recorded[0]["status"], "passed");
    assert_eq!(recorded[0]["command"], "echo restart verify");
    assert_eq!(recorded[0]["recipeID"], "verify-unit");
    assert_eq!(recorded[0]["jobID"], job_id);
    assert_eq!(recorded[0]["snapshotHash"], "sha256:restart");
    assert_eq!(recorded[0]["source"], "recipe");
    assert!(recorded[0].get("exitCode").is_some());

    // Let the restored job's terminal state persist before the second boot.
    wait_until("restored job terminal persisted", || async {
        let rows = harness.store.jobs_all().await.unwrap_or_default();
        rows.iter().any(|row| {
            row.get("id").and_then(Value::as_str) == Some(job_id)
                && row.pointer("/state/state").and_then(Value::as_str) == Some("succeeded")
        })
    })
    .await;

    // Second boot: the row is terminal so reattachment skips it; no duplicate
    // started/recorded events are emitted.
    let service2 = restored_service(Arc::clone(&harness.store), Arc::new(OkRunner)).await;
    let runtime2 = harness.restart().with_jobs(service2);
    runtime2.start().await.expect("second start");
    tokio::time::sleep(Duration::from_millis(60)).await;
    let events2 = harness
        .store
        .events_after(&harness.session, 0, 1000)
        .await
        .expect("events after second boot");
    assert_eq!(
        events2
            .iter()
            .filter(|event| {
                event.kind == "verification.recorded" && event.data["id"] == "ver_restart_async"
            })
            .count(),
        1
    );
    assert_eq!(
        events2
            .iter()
            .filter(|event| {
                event.kind == "verification.started" && event.data["id"] == "ver_restart_async"
            })
            .count(),
        1
    );
}
