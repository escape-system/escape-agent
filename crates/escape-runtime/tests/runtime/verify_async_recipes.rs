//! `verify_on_stop` integration with configured async verification recipes:
//! auto-enqueue, pending suppression, per-repo routing and the sync fallback
//! (`docs/34-mission-runtime.md` §5.3.2).

use std::sync::Arc;
use std::time::Instant;

use escape_jobs::RunnerResult;
use serde_json::{Value, json};
use tokio::sync::Semaphore;

use crate::support::*;
use crate::verify_async_support::*;

async fn wait_row_status(
    harness: &Harness,
    repo: &str,
    snapshot_hash: &str,
    status: &str,
) -> escape_store::VerificationRecordRow {
    let deadline = Instant::now() + EVENT_WAIT;
    loop {
        let rows = harness
            .store
            .list_verifications(Some(repo), Some(snapshot_hash), None, 20)
            .await
            .unwrap_or_default();
        if let Some(row) = rows.into_iter().find(|row| row.status == status) {
            return row;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {status} row on {repo}@{snapshot_hash}"
        );
        tokio::time::sleep(POLL).await;
    }
}

fn queued_event_for(harness: &Harness, recipe_id: &str) -> Value {
    harness
        .sink
        .data("verification.queued")
        .into_iter()
        .find(|data| data["recipeID"] == recipe_id)
        .unwrap_or_else(|| panic!("missing queued event for {recipe_id}"))
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn auto_enqueues_recipe_and_suppresses_nudge() {
    let manifest = manifest_for("verify-unit", "echo verify");
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_async",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        move |work| {
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
            write_manifest(work, &manifest);
        },
    )
    .await;
    let permits = Arc::new(Semaphore::new(0));
    let service = service_with_runner(
        Arc::clone(&harness.store),
        Arc::new(GatedRunner {
            permits: Arc::clone(&permits),
            result: RunnerResult::success(),
        }),
    );
    harness.runtime = harness.restart().with_jobs(Arc::clone(&service));

    harness.prompt("implement change").await;
    assert_eq!(
        harness.model.calls(),
        2,
        "auto-enqueue suppresses the nudge"
    );
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    assert_eq!(harness.sink.count("verification.queued"), 1);
    let repo = harness.work.to_string_lossy().into_owned();
    let queued = queued_event_for(&harness, "verify-unit");
    assert_eq!(queued["repoRoot"], repo);
    assert_eq!(queued["scope"], "root");
    let snapshot = queued["snapshotHash"]
        .as_str()
        .expect("snapshotHash")
        .to_owned();
    let job_id = queued["jobID"].as_str().expect("jobID").to_owned();
    let row = wait_row_status(&harness, &repo, &snapshot, "running").await;
    assert_eq!(row.id, queued["id"].as_str().unwrap());
    assert_eq!(row.recipe_id.as_deref(), Some("verify-unit"));
    assert_eq!(row.source, "recipe");
    assert_eq!(row.job_id.as_deref(), Some(job_id.as_str()));

    let job = service.job(&job_id).await.expect("verification job");
    assert_eq!(job.label.as_deref(), Some("verify:verify-unit"));
    assert!(!job.notify_on_finish);
    assert_eq!(job.owner_session.as_deref(), Some(harness.session.as_str()));
    assert_eq!(job.cwd, harness.work);
    assert_eq!(
        job.metadata.as_ref().unwrap()["verification"]["recipeID"],
        "verify-unit"
    );
    assert_eq!(
        job.metadata.as_ref().unwrap()["verification"]["repoRoot"],
        repo
    );
    let mission = harness
        .runtime
        .active_mission(&harness.session)
        .await
        .expect("mission")
        .expect("active mission");
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 10)
        .await
        .unwrap();
    assert!(deliveries.iter().any(|delivery| {
        delivery.idempotency_key
            == format!("verify:{}:{}:{}:verify-unit", mission.id, repo, snapshot)
    }));

    permits.add_permits(1);
    let row = wait_row_status(&harness, &repo, &snapshot, "passed").await;
    assert_eq!(row.exit_code, Some(0));
    let recorded = harness
        .sink
        .data("verification.recorded")
        .into_iter()
        .find(|data| data["id"] == queued["id"])
        .expect("recorded event");
    assert_eq!(recorded["status"], "passed");
    let states = harness
        .runtime
        .mission_unverified_states(&harness.session)
        .await;
    assert!(
        states.is_empty(),
        "passing recipe satisfies snapshot: {states:?}"
    );
}

#[tokio::test]
async fn pending_verification_suppresses_nudge_on_next_turn() {
    let manifest = manifest_for("verify-unit", "echo verify");
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_pending",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() { let _ = 1; }\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("first done"),
            text_script("second turn while verification pending"),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        move |work| {
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
            write_manifest(work, &manifest);
        },
    )
    .await;
    let permits = Arc::new(Semaphore::new(0));
    let service = service_with_runner(
        Arc::clone(&harness.store),
        Arc::new(GatedRunner {
            permits: Arc::clone(&permits),
            result: RunnerResult::success(),
        }),
    );
    harness.runtime = harness.restart().with_jobs(Arc::clone(&service));

    harness.prompt("implement").await;
    assert_eq!(harness.model.calls(), 2);
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    let repo = harness.work.to_string_lossy().into_owned();
    let queued = queued_event_for(&harness, "verify-unit");
    let snapshot = queued["snapshotHash"].as_str().unwrap().to_owned();
    wait_row_status(&harness, &repo, &snapshot, "running").await;

    harness.prompt("follow up without edits").await;
    assert_eq!(
        harness.model.calls(),
        3,
        "pending verification suppresses the nudge without another model step"
    );
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    assert_eq!(harness.sink.count("verification.queued"), 1);
    assert_eq!(service.jobs(None, true).await.len(), 1);
    permits.add_permits(1);
}

#[tokio::test]
async fn per_repo_recipe_routing_enqueues_each_repo_recipe() {
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_a",
                json!({
                    "path": "repo_a/src/a.rs",
                    "content": "pub fn a() -> i32 { 1 }\n",
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "write",
                "call_write_b",
                json!({
                    "path": "repo_b/src/b.rs",
                    "content": "pub fn b() -> i32 { 2 }\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("both repos edited"),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        |work| {
            for (repo, recipe_id, command) in [
                ("repo_a", "verify-a", "echo a"),
                ("repo_b", "verify-b", "echo b"),
            ] {
                let root = work.join(repo);
                std::fs::create_dir_all(root.join("src")).unwrap();
                std::fs::write(
                    root.join("Cargo.toml"),
                    format!("[package]\nname = \"{repo}\"\n"),
                )
                .unwrap();
                write_manifest(&root, &manifest_for(recipe_id, command));
            }
        },
    )
    .await;
    let permits = Arc::new(Semaphore::new(0));
    let service = service_with_runner(
        Arc::clone(&harness.store),
        Arc::new(GatedRunner {
            permits: Arc::clone(&permits),
            result: RunnerResult::success(),
        }),
    );
    harness.runtime = harness.restart().with_jobs(Arc::clone(&service));

    harness.prompt("edit both repos").await;
    assert_eq!(harness.model.calls(), 3);
    assert_eq!(harness.sink.count("verification.nudge"), 0);
    assert_eq!(harness.sink.count("verification.queued"), 2);

    let repo_a = harness.work.join("repo_a").to_string_lossy().into_owned();
    let repo_b = harness.work.join("repo_b").to_string_lossy().into_owned();
    let event_a = queued_event_for(&harness, "verify-a");
    let event_b = queued_event_for(&harness, "verify-b");
    assert_eq!(event_a["repoRoot"], repo_a);
    assert_eq!(event_b["repoRoot"], repo_b);
    assert_ne!(event_a["snapshotHash"], event_b["snapshotHash"]);

    let jobs = service.jobs(None, true).await;
    assert_eq!(jobs.len(), 2, "one job per repo recipe: {jobs:?}");
    let job_a = jobs
        .iter()
        .find(|job| job.label.as_deref() == Some("verify:verify-a"))
        .expect("repo A job");
    let job_b = jobs
        .iter()
        .find(|job| job.label.as_deref() == Some("verify:verify-b"))
        .expect("repo B job");
    assert_eq!(job_a.cwd, harness.work.join("repo_a"));
    assert_eq!(job_b.cwd, harness.work.join("repo_b"));
    assert_eq!(job_a.command, "echo a");
    assert_eq!(job_b.command, "echo b");
    assert_eq!(
        job_a.metadata.as_ref().unwrap()["verification"]["repoRoot"],
        repo_a
    );
    assert_eq!(
        job_b.metadata.as_ref().unwrap()["verification"]["repoRoot"],
        repo_b
    );

    let hash_a = event_a["snapshotHash"].as_str().unwrap().to_owned();
    let hash_b = event_b["snapshotHash"].as_str().unwrap().to_owned();
    permits.add_permits(2);
    wait_row_status(&harness, &repo_a, &hash_a, "passed").await;
    wait_row_status(&harness, &repo_b, &hash_b, "passed").await;
    assert!(
        harness
            .runtime
            .mission_unverified_states(&harness.session)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn sync_recipe_does_not_auto_enqueue_and_nudge_cap_applies() {
    let manifest = json!({
        "version": 1,
        "repos": [{
            "id": "escape",
            "root": ".",
            "verification": [{
                "id": "verify-sync",
                "command": "echo sync",
                "async": false
            }]
        }]
    })
    .to_string();
    let mut harness = Harness::new_with_setup(
        vec![
            named_tool_script(
                "write",
                "call_write_sync",
                json!({
                    "path": "src/main.rs",
                    "content": "fn main() {}\n",
                    "expectation": expectation(),
                }),
            ),
            text_script("Stopping once."),
            text_script("Stopping twice."),
            text_script("Stopping after cap."),
        ],
        Arc::new(AllowAll),
        json!({"verify_on_stop": true}),
        None,
        move |work| {
            std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
            write_manifest(work, &manifest);
        },
    )
    .await;
    let permits = Arc::new(Semaphore::new(0));
    let service = service_with_runner(
        Arc::clone(&harness.store),
        Arc::new(GatedRunner {
            permits: Arc::clone(&permits),
            result: RunnerResult::success(),
        }),
    );
    harness.runtime = harness.restart().with_jobs(Arc::clone(&service));

    harness.prompt("implement").await;
    assert_eq!(harness.model.calls(), 4);
    assert_eq!(harness.sink.count("verification.nudge"), 2);
    assert_eq!(harness.sink.count("verification.queued"), 0);
    assert!(service.jobs(None, true).await.is_empty());
}
