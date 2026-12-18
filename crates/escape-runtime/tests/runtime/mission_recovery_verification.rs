//! Boot reconciliation of restored jobs and verification ledger rows
//! (`docs/34-mission-runtime.md` §5.1.4).
//!
//! `JobService::restore` leaves queued jobs runnable and terminalizes running
//! jobs as interrupted; the runtime boot pass records a terminal restart
//! signature for `running` verification rows while keeping `queued` rows for
//! the async watchers.

use std::sync::Arc;

use escape_jobs::JobState;
use escape_types::payload::{EventPayload, VerificationQueued, VerificationStarted};
use escape_types::{EventId, VerificationId, VerifyScope};
use serde_json::json;

use crate::mission_recovery_helpers::*;
use crate::support::*;

async fn seed_verification(harness: &Harness, kind: &str, data: serde_json::Value, created: i64) {
    harness
        .store
        .append_event(escape_store::NewEvent {
            id: EventId::new().as_str().to_owned(),
            aggregate_id: harness.session.clone(),
            kind: kind.to_owned(),
            data,
            durable: true,
            version: 1,
            created,
        })
        .await
        .expect("seed verification event");
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn restart_preserves_queued_jobs_and_reconciles_running_verifications() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("verification recovery"))
        .await
        .expect("mission");
    let now = escape_types::now_millis();
    let repo_root = harness.work.to_string_lossy().into_owned();

    // A queued command job must resume after boot; a running command job is
    // terminalized as interrupted by `JobService::restore`.
    let queued = stored_job(
        "job_10",
        "echo queued",
        JobState::Queued,
        &harness.session,
        &harness.work,
        now - 20,
    );
    let mut running = stored_job(
        "job_11",
        "cargo test",
        JobState::Running,
        &harness.session,
        &harness.work,
        now - 10,
    );
    running.started_ms = Some(now - 5);
    harness
        .store
        .save_job(&serde_json::to_value(&queued).expect("queued json"))
        .await
        .expect("save queued job");
    harness
        .store
        .save_job(&serde_json::to_value(&running).expect("running json"))
        .await
        .expect("save running job");

    let running_id = VerificationId::from_wire("ver_running_restart");
    let queued_id = VerificationId::from_wire("ver_queued_restart");
    let queued_payload = VerificationQueued {
        session_id: harness.session.clone(),
        id: running_id.clone(),
        repo_root: repo_root.clone(),
        snapshot_hash: "sha256:restart".to_owned(),
        scope: VerifyScope::Root,
        paths: None,
        recipe_id: Some("verify-unit".to_owned()),
        job_id: Some("job_11".to_owned()),
    };
    let started_payload = VerificationStarted {
        session_id: harness.session.clone(),
        id: running_id,
        repo_root: repo_root.clone(),
        snapshot_hash: "sha256:restart".to_owned(),
        scope: VerifyScope::Root,
        paths: None,
        recipe_id: Some("verify-unit".to_owned()),
        job_id: Some("job_11".to_owned()),
    };
    let queued_only = VerificationQueued {
        session_id: harness.session.clone(),
        id: queued_id,
        repo_root,
        snapshot_hash: "sha256:restart".to_owned(),
        scope: VerifyScope::Root,
        paths: None,
        recipe_id: Some("verify-unit".to_owned()),
        job_id: None,
    };
    seed_verification(
        &harness,
        VerificationQueued::TYPE,
        queued_payload.data(),
        now,
    )
    .await;
    seed_verification(
        &harness,
        VerificationStarted::TYPE,
        started_payload.data(),
        now,
    )
    .await;
    seed_verification(&harness, VerificationQueued::TYPE, queued_only.data(), now).await;

    let rows = harness
        .store
        .list_verifications(None, None, Some(&harness.session), 50)
        .await
        .expect("verifications");
    assert!(rows.iter().any(|row| {
        row.id == "ver_running_restart"
            && row.status == "running"
            && row.job_id.as_deref() == Some("job_11")
    }));
    assert!(rows.iter().any(|row| {
        row.id == "ver_queued_restart" && row.status == "queued" && row.job_id.is_none()
    }));

    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = restore_job_service(
        Arc::clone(&harness.store),
        Arc::clone(&events),
        Arc::clone(&clock),
    )
    .await;

    let restored = service.job("job_11").await.expect("restored running job");
    match restored.state {
        JobState::Failed { exit, message } => {
            assert_eq!(exit, -1);
            assert!(
                message.contains("interrupted by a restart"),
                "restore message: {message}"
            );
        }
        other => panic!("expected interrupted failure, got {other:?}"),
    }
    wait_for("queued job resumed and succeeded", || {
        let service = Arc::clone(&service);
        async move {
            service
                .job("job_10")
                .await
                .is_some_and(|job| matches!(job.state, JobState::Succeeded { .. }))
        }
    })
    .await;

    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start runtime");

    let rows = harness
        .store
        .list_verifications(None, None, Some(&harness.session), 50)
        .await
        .expect("verifications");
    let reconciled = rows
        .iter()
        .find(|row| row.id == "ver_running_restart")
        .expect("running row reconciled");
    assert_eq!(reconciled.status, "cancelled", "{reconciled:?}");
    assert_eq!(
        reconciled.failure_signature.as_deref(),
        Some("restart:verification_interrupted")
    );
    assert_eq!(reconciled.exit_code, Some(-1));
    assert_eq!(reconciled.job_id.as_deref(), Some("job_11"));
    assert_eq!(reconciled.recipe_id.as_deref(), Some("verify-unit"));
    assert_eq!(reconciled.source, "recipe");
    assert_eq!(
        reconciled.mission_id.as_deref(),
        Some(mission.id.as_str()),
        "reconciled evidence resolves the active mission"
    );
    let queued_row = rows
        .iter()
        .find(|row| row.id == "ver_queued_restart")
        .expect("queued row stays");
    assert_eq!(
        queued_row.status, "queued",
        "queued rows stay for C3 async watchers"
    );
    assert_eq!(queued_row.mission_id.as_deref(), Some(mission.id.as_str()));

    let ledger = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    assert!(
        ledger.iter().any(|event| {
            event.kind == "verification.recorded"
                && event.data["id"] == "ver_running_restart"
                && event.data["status"] == "cancelled"
                && event.data["failureSignature"] == "restart:verification_interrupted"
        }),
        "{:?}",
        ledger
            .iter()
            .map(|event| event.kind.clone())
            .collect::<Vec<_>>()
    );
}
