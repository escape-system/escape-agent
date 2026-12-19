//! Scenario 2 (parent): reopen the SIGKILLed SQLite database and run real boot
//! recovery: every durable row survives, exactly one recovery continuation is
//! scheduled per `(mission, checkpoint)`, and a second restart duplicates
//! nothing.

use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_config::{ConfigService, LoadOptions};
use escape_jobs::JobKind;
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_runtime::{ModelClient, Runtime, RuntimeConfig};
use escape_store::{MessageQuery, Order, Store};
use escape_tools::ToolRegistry;
use serde_json::{Value, json};
#[cfg(unix)]
use std::os::unix::process::ExitStatusExt;

use crate::fault_restart_child::{CHECKPOINT, CHILD_SESSION, KillChild, MISSION, SESSION};
use crate::jobs_support::{PersistingWakeEvents, TestClock, restore_service};
use crate::support::*;

fn value_contains_text(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| value_contains_text(item, needle)),
        Value::Object(map) => map.values().any(|item| value_contains_text(item, needle)),
        _ => false,
    }
}

fn resume_jobs(jobs: &[escape_jobs::Job]) -> Vec<&escape_jobs::Job> {
    jobs.iter()
        .filter(|job| {
            job.kind == JobKind::Prompt && job.label.as_deref() == Some("runtime:mission_resume")
        })
        .collect()
}

fn runtime_config(store: Arc<Store>, work: &Path, sink: &TestSink) -> RuntimeConfig {
    let config = ConfigService::load(
        LoadOptions::new(work)
            .with_env("HOME", path(work))
            .with_env("USERPROFILE", path(work))
            .with_env("XDG_CONFIG_HOME", path(&work.join("config")))
            .with_env("ProgramData", path(&work.join("programdata")))
            .with_env("ESCAPE_CONFIG", path(&work.join("missing.json")))
            .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
    )
    .expect("config");
    let catalog = Arc::new(Catalog::from_snapshot(CATALOG).expect("catalog"));
    RuntimeConfig {
        store: Arc::clone(&store),
        config: Arc::new(config),
        catalog: Arc::new(escape_llm::CatalogCell::from_arc(catalog)),
        client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
        tools: Arc::new(ToolRegistry::with_defaults()),
        sink: Arc::new(sink.clone()),
        permissions: Arc::new(AllowAll),
    }
}

fn build_runtime(config: RuntimeConfig, jobs: Arc<escape_jobs::JobService>) -> Runtime {
    Runtime::new_with_model_client(
        config,
        ScriptedModel::new(vec![text_script("recovered")]) as Arc<dyn ModelClient>,
    )
    .with_jobs(jobs)
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn sigkill_preserves_mission_ledger_and_recovers_once() {
    let root = tempfile::tempdir().expect("temp dir");
    let db = root.path().join("fault.db");
    let work = root.path().join("work");
    std::fs::create_dir_all(work.join("src")).expect("work");
    std::fs::write(work.join("Cargo.toml"), "[package]\nname = \"demo\"\n").expect("cargo");
    let marker = root.path().join("ready");
    let mut child = KillChild::spawn(&db, &work, &marker);
    let deadline = Instant::now() + Duration::from_secs(20);
    while !marker.exists() {
        assert!(Instant::now() < deadline, "child never wrote ready marker");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let status = child.sigkill();
    #[cfg(unix)]
    assert_eq!(
        status.signal(),
        Some(9),
        "child must die from SIGKILL: {status:?}"
    );
    #[cfg(not(unix))]
    assert!(
        !status.success(),
        "child must die from forced termination: {status:?}"
    );

    // Reopen the killed process's SQLite file (stale lock takeover).
    let store = Arc::new(Store::open(&db).await.expect("reopen after SIGKILL"));
    let mission = store
        .get_mission(MISSION)
        .await
        .expect("mission")
        .expect("survived");
    assert_eq!(mission.status, "active");
    let checkpoint = store
        .latest_checkpoint(MISSION)
        .await
        .expect("checkpoint")
        .expect("checkpoint survived");
    assert_eq!(checkpoint.id, CHECKPOINT);
    let verifications = store
        .list_verifications(Some(&path(&work)), None, None, 10)
        .await
        .expect("verifications");
    assert_eq!(verifications.len(), 1);
    assert_eq!(verifications[0].status, "passed");
    let mutations = store
        .list_mutations(&path(&work), 10)
        .await
        .expect("mutations");
    assert_eq!(mutations.len(), 1);
    let inbox_before = store.list_inbox(CHILD_SESSION).await.expect("inbox");
    assert_eq!(inbox_before.len(), 1, "pending inbox survived");
    let jobs_before = store.jobs_all().await.expect("jobs");
    assert!(
        jobs_before
            .iter()
            .any(|row| row["id"] == json!("job_fixture_queued"))
    );
    assert!(
        jobs_before
            .iter()
            .any(|row| row["id"] == json!("job_fixture_retry"))
    );

    let sink = TestSink::default();
    let config = runtime_config(Arc::clone(&store), &work, &sink);
    let clock = TestClock::new(1_700_000_000_000);
    let events = Arc::new(PersistingWakeEvents::default());
    let restored =
        restore_service(Arc::clone(&store), Arc::clone(&events), Arc::clone(&clock)).await;
    let runtime = build_runtime(config.clone(), Arc::clone(&restored));
    events.attach(&store, &runtime);
    runtime.start().await.expect("first boot recovery");

    let jobs = restored.jobs(None, true).await;
    let resumes = resume_jobs(&jobs);
    assert_eq!(
        resumes.len(),
        1,
        "exactly one recovery continuation: {jobs:?}"
    );
    let key = format!("resume:{MISSION}:{CHECKPOINT}");
    assert!(
        resumes[0]
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains(&key)
    );
    let deliveries = store
        .list_deliveries(MISSION, 50)
        .await
        .expect("deliveries");
    assert_eq!(
        deliveries
            .iter()
            .filter(|row| row.idempotency_key == key)
            .count(),
        1,
        "continuation claim once: {deliveries:?}"
    );
    let restored_retry = restored
        .job("job_fixture_retry")
        .await
        .expect("retry job survived restore");
    assert!(matches!(
        restored_retry.state,
        escape_jobs::JobState::Scheduled { .. }
    ));
    assert_eq!(
        restored_retry.metadata.as_ref().expect("retry metadata")["retry"]["attempt"],
        json!(1)
    );
    let restored_queued = restored
        .job("job_fixture_queued")
        .await
        .expect("queued job");
    assert_eq!(restored_queued.kind, JobKind::Command);
    let inbox_after = store.list_inbox(CHILD_SESSION).await.expect("inbox");
    let child_messages = store
        .list_messages(MessageQuery {
            session_id: CHILD_SESSION.to_owned(),
            limit: 50,
            order: Order::Asc,
            cursor: None,
            kind: None,
        })
        .await
        .expect("child messages")
        .items;
    let message_hits = child_messages
        .iter()
        .filter(|message| value_contains_text(message, "pending inbox survives"))
        .count();
    assert!(
        inbox_after.len() + message_hits <= 1,
        "inbox row not duplicated across restart: inbox={inbox_after:?} messages={message_hits}"
    );

    // Second restart over the same store must not duplicate the continuation,
    // inbox rows, deliveries or jobs.
    let events2 = Arc::new(PersistingWakeEvents::default());
    let restored2 =
        restore_service(Arc::clone(&store), Arc::clone(&events2), Arc::clone(&clock)).await;
    let runtime2 = build_runtime(config.clone(), Arc::clone(&restored2));
    events2.attach(&store, &runtime2);
    runtime2.start().await.expect("second boot recovery");
    let jobs2 = restored2.jobs(None, true).await;
    assert_eq!(
        resume_jobs(&jobs2).len(),
        1,
        "no duplicate continuation: {jobs2:?}"
    );
    let deliveries_after = store
        .list_deliveries(MISSION, 50)
        .await
        .expect("deliveries");
    assert_eq!(
        deliveries_after
            .iter()
            .filter(|row| row.idempotency_key == key)
            .count(),
        1,
        "delivery claimed exactly once"
    );
    let checkpoints = store
        .checkpoints_for_session(SESSION, 50)
        .await
        .expect("checkpoints");
    assert_eq!(
        checkpoints
            .iter()
            .filter(|row| row.trigger == "recovery")
            .count(),
        1,
        "recovery checkpoint written once: {checkpoints:?}"
    );
    let inbox_final = store.list_inbox(SESSION).await.expect("inbox");
    assert!(inbox_final.len() <= 1);
    let events_log = store.events_after(SESSION, 0, 500).await.expect("events");
    let value: Vec<Value> = events_log
        .iter()
        .filter(|event| event.kind == "session.inbox.delivered")
        .map(|event| event.data.clone())
        .collect();
    assert!(
        value.len() <= 1,
        "inbox delivered at most once across restarts: {value:?}"
    );
}
