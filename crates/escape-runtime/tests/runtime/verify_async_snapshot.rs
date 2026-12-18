//! Stale-snapshot verification semantics (`docs/34-mission-runtime.md`
//! §5.3.2): evidence recorded for its captured snapshot never clears newer
//! edits.

use std::sync::Arc;

use escape_store::NewEvent;
use escape_types::payload::{EventPayload, MutationRecorded};
use escape_types::{EventId, now_millis};
use serde_json::json;
use tokio::sync::Semaphore;

use crate::support::*;
use crate::verify_async_support::*;

#[tokio::test]
async fn stale_snapshot_records_its_own_evidence_only() {
    let harness = Harness::new_with_setup(vec![], Arc::new(AllowAll), json!({}), None, |work| {
        std::fs::create_dir_all(work.join("src")).unwrap();
        std::fs::write(work.join("src/main.rs"), "pub fn v() -> i32 { 1 }\n").unwrap();
    })
    .await;
    let permits = Arc::new(Semaphore::new(0));
    let runner = Arc::new(GatedRunner {
        permits: Arc::clone(&permits),
        result: escape_jobs::RunnerResult::success(),
    });
    let service = service_with_runner(Arc::clone(&harness.store), runner);
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let repo = harness.work.to_string_lossy().into_owned();
    let payload = MutationRecorded {
        session_id: harness.session.clone(),
        actor_session_id: None,
        tool_call_id: None,
        tool: "write".to_owned(),
        action: "fs.write".to_owned(),
        repo_root: repo.clone(),
        snapshot_hash: "placeholder".to_owned(),
        files: vec!["src/main.rs".to_owned()],
        mission_id: None,
    };
    harness
        .store
        .append_event(NewEvent {
            id: EventId::new().as_str().to_owned(),
            aggregate_id: harness.session.clone(),
            kind: MutationRecorded::TYPE.to_owned(),
            data: payload.data(),
            durable: true,
            version: 1,
            created: now_millis(),
        })
        .await
        .expect("seed mutation");
    let hash_a = runtime.verification_snapshot_hash(&harness.work).await;
    let rec = recipe("verify-unit", "echo verify");
    let queued = runtime
        .enqueue_verification_recipe(&harness.session, &harness.work, &rec, &hash_a)
        .await
        .expect("enqueue")
        .expect("queued");

    // Newer edit while the verification for snapshot A is still pending.
    std::fs::write(
        harness.work.join("src/main.rs"),
        "pub fn v() -> i32 { 2 }\n",
    )
    .unwrap();
    let hash_b = runtime.verification_snapshot_hash(&harness.work).await;
    assert_ne!(hash_a, hash_b);
    permits.add_permits(1);
    let row = wait_row(&harness, &repo, &hash_a, "snapshot A passed", |row| {
        row.id == queued.verification_id.as_str() && row.status == "passed"
    })
    .await;
    assert_eq!(
        row.snapshot_hash, hash_a,
        "evidence stays on its captured snapshot"
    );
    let states = runtime.mission_unverified_states(&harness.session).await;
    let state = states
        .iter()
        .find(|state| state.repo_root == repo)
        .expect("unverified repo state");
    assert_eq!(state.snapshot_hash, hash_b);
    assert_eq!(state.unverified_files, vec!["src/main.rs".to_owned()]);
    assert!(state.failed_verifications.is_empty());
    let newer_rows = harness
        .store
        .list_verifications(Some(&repo), Some(&hash_b), None, 10)
        .await
        .expect("newer rows");
    assert!(
        newer_rows.is_empty(),
        "stale evidence never claims the newer snapshot"
    );
}
