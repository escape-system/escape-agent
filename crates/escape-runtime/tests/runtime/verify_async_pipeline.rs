//! Async verification pipeline: enqueue/coalesce/idempotency, durable wire
//! events, status mapping, timeout and stale-snapshot semantics
//! (`docs/34-mission-runtime.md` §5.3.2).

use std::sync::Arc;

use escape_jobs::JobState;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::support::*;
use crate::verify_async_support::*;

#[tokio::test]
async fn enqueue_emits_queued_started_recorded_and_maps_success() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let service = service_with_runner(Arc::clone(&harness.store), Arc::new(OkRunner));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let repo = harness.work.to_string_lossy().into_owned();
    let hash = runtime.verification_snapshot_hash(&harness.work).await;
    let rec = recipe("verify-unit", "echo verify ok");
    let queued = runtime
        .enqueue_verification_recipe(&harness.session, &harness.work, &rec, &hash)
        .await
        .expect("enqueue")
        .expect("first enqueue queues a job");
    assert_eq!(queued.repo_root, repo);
    assert_eq!(queued.snapshot_hash, hash);
    assert_eq!(queued.recipe_id, "verify-unit");

    let row = wait_row(&harness, &repo, &hash, "verification row passed", |row| {
        row.id == queued.verification_id.as_str() && row.status == "passed"
    })
    .await;
    assert_eq!(row.source, "recipe");
    assert_eq!(row.command, "echo verify ok");
    assert_eq!(row.recipe_id.as_deref(), Some("verify-unit"));
    assert_eq!(row.job_id.as_deref(), Some(queued.job_id.as_str()));
    assert_eq!(row.exit_code, Some(0));
    assert!(row.duration_ms.is_some(), "duration recorded: {row:?}");

    assert_eq!(harness.sink.count("verification.queued"), 1);
    assert_eq!(harness.sink.count("verification.started"), 1);
    assert_eq!(harness.sink.count("verification.recorded"), 1);
    let queued_event = harness.sink.data("verification.queued").remove(0);
    assert_eq!(queued_event["id"], queued.verification_id.as_str());
    assert_eq!(queued_event["recipeID"], "verify-unit");
    assert_eq!(queued_event["jobID"], queued.job_id.as_str());
    assert_eq!(queued_event["repoRoot"], repo);
    assert_eq!(queued_event["snapshotHash"], hash);
    assert_eq!(queued_event["scope"], "root");
    assert!(queued_event.get("paths").is_none());
    let started_event = harness.sink.data("verification.started").remove(0);
    assert_eq!(started_event["id"], queued.verification_id.as_str());
    assert_eq!(started_event["jobID"], queued.job_id.as_str());
    let recorded_event = harness.sink.data("verification.recorded").remove(0);
    assert_eq!(recorded_event["id"], queued.verification_id.as_str());
    assert_eq!(recorded_event["status"], "passed");
    assert_eq!(recorded_event["source"], "recipe");
    assert_eq!(recorded_event["exitCode"], 0);
    assert_eq!(recorded_event["command"], "echo verify ok");
    assert!(recorded_event.get("failureSignature").is_none());

    let job = service.job(&queued.job_id).await.expect("queued job");
    assert_eq!(job.label.as_deref(), Some("verify:verify-unit"));
    assert!(!job.notify_on_finish);
    assert_eq!(job.owner_session.as_deref(), Some(harness.session.as_str()));
    assert_eq!(
        job.metadata.as_ref().unwrap()["verification"]["recipeID"],
        "verify-unit"
    );
    assert_eq!(
        job.metadata.as_ref().unwrap()["verification"]["snapshotHash"],
        hash
    );
    assert_eq!(job.cwd, harness.work);

    let mission = runtime
        .active_mission(&harness.session)
        .await
        .expect("mission")
        .expect("active mission");
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 10)
        .await
        .expect("deliveries");
    let key = format!("verify:{}:{}:{}:verify-unit", mission.id, repo, hash);
    assert!(deliveries.iter().any(|row| {
        row.idempotency_key == key
            && row.direction == "out"
            && row.ref_id == queued.verification_id.as_str()
    }));
    let ledger = runtime
        .mission_events(&mission.id, 0, 100)
        .await
        .expect("mission events");
    for kind in [
        "verification.queued",
        "verification.started",
        "verification.recorded",
    ] {
        assert!(
            ledger
                .iter()
                .any(|event| event.kind == kind
                    && event.data["id"] == queued.verification_id.as_str()),
            "missing ledger mirror {kind}: {ledger:?}"
        );
    }
}

#[tokio::test]
async fn duplicate_enqueue_is_idempotent_and_per_recipe_keys_coalesce() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let permits = Arc::new(Semaphore::new(0));
    let runner = Arc::new(GatedRunner {
        permits: Arc::clone(&permits),
        result: escape_jobs::RunnerResult::success(),
    });
    let service = service_with_runner(Arc::clone(&harness.store), runner);
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let repo = harness.work.to_string_lossy().into_owned();
    let hash = runtime.verification_snapshot_hash(&harness.work).await;
    let first = recipe("verify-unit", "echo verify");
    let second = recipe("verify-lint", "echo lint");

    let (first_outcome, second_outcome) = tokio::join!(
        runtime.enqueue_verification_recipe(&harness.session, &harness.work, &first, &hash),
        runtime.enqueue_verification_recipe(&harness.session, &harness.work, &first, &hash),
    );
    let outcomes = [
        first_outcome.expect("first enqueue"),
        second_outcome.expect("second enqueue"),
    ];
    let mut queued = outcomes.into_iter().flatten();
    let one = queued
        .next()
        .expect("one of the concurrent enqueues claims the key");
    assert!(
        queued.next().is_none(),
        "duplicate key is claimed exactly once"
    );
    assert!(
        runtime
            .enqueue_verification_recipe(&harness.session, &harness.work, &first, &hash)
            .await
            .expect("third enqueue")
            .is_none()
    );
    let other = runtime
        .enqueue_verification_recipe(&harness.session, &harness.work, &second, &hash)
        .await
        .expect("second recipe")
        .expect("distinct recipe id has its own key");
    assert_ne!(one.job_id, other.job_id);

    let jobs = service.jobs(None, true).await;
    assert_eq!(jobs.len(), 2, "two jobs total: {jobs:?}");
    assert_eq!(harness.sink.count("verification.queued"), 2);
    permits.add_permits(2);
    wait_row(&harness, &repo, &hash, "verify-unit passed", |row| {
        row.id == one.verification_id.as_str() && row.status == "passed"
    })
    .await;
    wait_row(&harness, &repo, &hash, "verify-lint passed", |row| {
        row.id == other.verification_id.as_str() && row.status == "passed"
    })
    .await;
    assert_eq!(harness.sink.count("verification.recorded"), 2);
    assert_eq!(
        harness
            .sink
            .data("verification.recorded")
            .iter()
            .filter(|data| data["id"] == one.verification_id.as_str())
            .count(),
        1
    );
}

#[tokio::test]
async fn failed_and_cancelled_jobs_map_to_terminal_statuses() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let repo = harness.work.to_string_lossy().into_owned();
    let hash = harness
        .runtime
        .verification_snapshot_hash(&harness.work)
        .await;

    let failing = service_with_runner(
        Arc::clone(&harness.store),
        Arc::new(FailRunner {
            exit: 3,
            message: "boom".to_owned(),
        }),
    );
    let runtime = harness.restart().with_jobs(Arc::clone(&failing));
    let failed = runtime
        .enqueue_verification_recipe(
            &harness.session,
            &harness.work,
            &recipe("verify-fail", "echo fail"),
            &hash,
        )
        .await
        .expect("enqueue fail")
        .expect("queued");
    let row = wait_row(&harness, &repo, &hash, "failed row", |row| {
        row.id == failed.verification_id.as_str() && row.status == "failed"
    })
    .await;
    assert_eq!(row.exit_code, Some(3));
    let signature = row.failure_signature.clone().unwrap_or_default();
    assert_eq!(signature, "failed:exit=3:cmd=echo fail");
    let job = failing.job(&failed.job_id).await.expect("failed job");
    assert_eq!(assert_job_terminal(&job), "failed");
    assert_eq!(
        harness.sink.data("verification.recorded")[0]["status"],
        "failed"
    );

    let hanging = service_with_runner(Arc::clone(&harness.store), Arc::new(HangingRunner));
    let runtime = harness.restart().with_jobs(Arc::clone(&hanging));
    let cancelled = runtime
        .enqueue_verification_recipe(
            &harness.session,
            &harness.work,
            &recipe("verify-cancel", "echo cancel"),
            &hash,
        )
        .await
        .expect("enqueue cancel")
        .expect("queued");
    wait_until("cancel job running", || async {
        hanging
            .job(&cancelled.job_id)
            .await
            .is_some_and(|job| matches!(job.state, JobState::Running))
    })
    .await;
    assert!(hanging.cancel(&cancelled.job_id).await.expect("cancel"));
    let row = wait_row(&harness, &repo, &hash, "cancelled row", |row| {
        row.id == cancelled.verification_id.as_str() && row.status == "cancelled"
    })
    .await;
    assert_eq!(
        row.failure_signature.as_deref(),
        Some("cancelled:exit=none:cmd=echo cancel")
    );
    let recorded: Vec<Value> = harness
        .sink
        .data("verification.recorded")
        .into_iter()
        .filter(|data| data["id"] == cancelled.verification_id.as_str())
        .collect();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0]["status"], "cancelled");
}

#[tokio::test]
async fn recipe_timeout_cancels_job_and_records_timeout() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let service = service_with_runner(Arc::clone(&harness.store), Arc::new(HangingRunner));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let repo = harness.work.to_string_lossy().into_owned();
    let hash = runtime.verification_snapshot_hash(&harness.work).await;
    let mut rec = recipe("verify-slow", "echo slow");
    rec.timeout_ms = Some(40);
    let queued = runtime
        .enqueue_verification_recipe(&harness.session, &harness.work, &rec, &hash)
        .await
        .expect("enqueue")
        .expect("queued");
    let row = wait_row(&harness, &repo, &hash, "timeout row", |row| {
        row.id == queued.verification_id.as_str() && row.status == "timeout"
    })
    .await;
    assert_eq!(
        row.failure_signature.as_deref(),
        Some("timeout:exit=none:cmd=echo slow")
    );
    assert!(
        row.duration_ms.is_some(),
        "timeout duration recorded: {row:?}"
    );
    let job = service.job(&queued.job_id).await.expect("job");
    assert!(matches!(job.state, JobState::Cancelled), "{:?}", job.state);
    let recorded = harness
        .sink
        .data("verification.recorded")
        .into_iter()
        .find(|data| data["id"] == queued.verification_id.as_str())
        .expect("recorded event");
    assert_eq!(recorded["status"], "timeout");
}
