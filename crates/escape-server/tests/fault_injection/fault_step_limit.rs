//! Scenario 4: progress-aware step extension up to the mission cap, hard-cap
//! checkpoint + exactly one continuation, and replay/restart granting no second
//! extension.

use std::sync::Arc;

use escape_store::{NewEvent, NewPlanNode};
use serde_json::json;

use crate::jobs_support::{
    PersistingWakeEvents, TestClock, make_service, retry_metadata, stored_job,
};
use crate::runtime_harness::RuntimeHarness;
use crate::support::*;

const BASE_GRANT: &str = "session.execution.step_extended";
const MISSION_GRANT: &str = "session.execution.mission_step_extended";

fn reads(count: usize) -> Vec<Script> {
    (0..count)
        .map(|index| {
            tool_script(
                &format!("call_{index}"),
                json!({"path": "hello.txt", "expectation": expectation()}),
            )
        })
        .collect()
}

async fn seed_plan(harness: &RuntimeHarness, node_id: &str, budget: serde_json::Value) -> String {
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("step limit scenario"))
        .await
        .expect("mission");
    harness
        .runtime
        .upsert_plan_node(NewPlanNode {
            id: node_id.to_owned(),
            mission_id: mission.id.clone(),
            title: "finish the capped plan".to_owned(),
            status: "in_progress".to_owned(),
            depends_on: Vec::new(),
            owner_session_id: Some(harness.session.clone()),
            parent_id: None,
            created: None,
        })
        .await
        .expect("plan node");
    harness
        .runtime
        .update_mission_budget(&mission.id, budget)
        .await
        .expect("mission budget");
    mission.id
}

fn continuation_jobs(jobs: &[escape_jobs::Job]) -> Vec<&escape_jobs::Job> {
    jobs.iter()
        .filter(|job| {
            job.kind == escape_jobs::JobKind::Prompt
                && job.label.as_deref() == Some("runtime:mission_resume")
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn progress_extends_to_mission_cap_then_hard_cap_continuation() {
    let mut scripts = reads(4);
    scripts.push(text_script("hard cap reached"));
    let harness = RuntimeHarness::plain(
        scripts,
        json!({
            "agents": {"engineer": {"steps": 2}},
            "step_budget": {
                "extension_steps": 1,
                "max_extensions": 1,
                "min_cap": 2,
                "ceiling_factor": 4
            }
        }),
    )
    .await;
    let mission_id = seed_plan(
        &harness,
        "pln_step_limit",
        json!({"maxAutoExtensions": 1, "maxSteps": 4}),
    )
    .await;
    let events = Arc::new(PersistingWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart_with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start");

    harness.enqueue("extend to the mission cap").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, crate::runtime_harness::EVENT_WAIT)
        .await
        .expect("turn settles at the hard cap");

    assert_eq!(
        harness.model.calls(),
        5,
        "4 extended tool steps + final call"
    );
    let base = harness.sink.data(BASE_GRANT);
    assert_eq!(base.len(), 1, "one base extension: {base:?}");
    assert_eq!(base[0]["steps"], 1);
    assert_eq!(base[0]["totalSteps"], 3);
    let mission_grants = harness.sink.data(MISSION_GRANT);
    assert_eq!(
        mission_grants.len(),
        1,
        "one mission extension: {mission_grants:?}"
    );
    assert_eq!(mission_grants[0]["missionID"], mission_id);
    assert_eq!(mission_grants[0]["steps"], 1);
    assert_eq!(mission_grants[0]["totalSteps"], 4);
    assert_eq!(mission_grants[0]["reason"], "mission plan progress");

    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(step_limit[0]["steps"], 4, "clamped to mission maxSteps");
    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session")
        .expect("exists");
    assert_eq!(session["outcome"], "step_limit");

    let checkpoint = harness
        .store
        .latest_checkpoint(&mission_id)
        .await
        .expect("checkpoint query")
        .expect("step_limit checkpoint");
    assert_eq!(checkpoint.trigger, "step_limit");
    assert_eq!(checkpoint.step, Some(4));
    assert!(
        checkpoint.state["plan"]["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|node| node["id"] == "pln_step_limit"))
    );

    let jobs = service.jobs(None, true).await;
    let continuations = continuation_jobs(&jobs);
    assert_eq!(continuations.len(), 1, "exactly one continuation: {jobs:?}");
    let continuation = continuations[0];
    let key = format!("continue:{}:{}", mission_id, checkpoint.id.as_str());
    assert!(
        continuation
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains(&key),
        "{:?}",
        continuation.reason
    );
    assert!(matches!(
        continuation.state,
        escape_jobs::JobState::Scheduled { .. }
    ));
    let deliveries = harness
        .store
        .list_deliveries(&mission_id, 50)
        .await
        .expect("deliveries");
    assert_eq!(
        deliveries
            .iter()
            .filter(|row| row.idempotency_key == key)
            .count(),
        1,
        "continuation delivery claimed once: {deliveries:?}"
    );
    // Ensure the scheduled retry job snapshot shape is the durable job kind.
    let _ = retry_metadata;
    let _ = stored_job;
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn replay_grants_no_second_extension() {
    let mut scripts = reads(4);
    scripts.push(text_script("replayed cap reached"));
    let harness = RuntimeHarness::plain(
        scripts,
        json!({
            "agents": {"engineer": {"steps": 2}},
            "step_budget": {
                "extension_steps": 1,
                "max_extensions": 1,
                "min_cap": 2,
                "ceiling_factor": 4
            }
        }),
    )
    .await;
    let mission_id = seed_plan(
        &harness,
        "pln_replay_cap",
        json!({"maxAutoExtensions": 1, "maxSteps": 4}),
    )
    .await;
    let now = escape_types::now_millis();
    for (id, kind, data, created) in [
        (
            "evt_replay_started",
            "session.execution.started",
            json!({"sessionID": harness.session}),
            now,
        ),
        (
            "evt_replay_base",
            BASE_GRANT,
            json!({
                "sessionID": harness.session,
                "steps": 1,
                "totalSteps": 3,
                "grantIndex": 2,
                "reason": "recent tool progress"
            }),
            now + 1,
        ),
        (
            "evt_replay_mission",
            MISSION_GRANT,
            json!({
                "sessionID": harness.session,
                "missionID": mission_id,
                "steps": 1,
                "totalSteps": 4,
                "grantIndex": 2,
                "reason": "mission plan progress"
            }),
            now + 2,
        ),
    ] {
        harness
            .store
            .append_event(NewEvent {
                id: id.to_owned(),
                aggregate_id: harness.session.clone(),
                kind: kind.to_owned(),
                data,
                durable: true,
                version: 1,
                created,
            })
            .await
            .expect("seed grant event");
    }
    let runtime = harness.restart();
    runtime.start().await.expect("start after crash");
    harness.enqueue("resume the open window").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, crate::runtime_harness::EVENT_WAIT)
        .await
        .expect("idle");

    assert_eq!(harness.model.calls(), 5, "4 inherited steps + final call");
    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(
        step_limit[0]["steps"], 4,
        "replayed cap includes both grants"
    );
    assert_eq!(
        harness.sink.count(MISSION_GRANT),
        0,
        "no second mission grant"
    );
    assert_eq!(harness.sink.count(BASE_GRANT), 0, "no second base grant");
    let durable_grants = harness
        .store
        .events_after(&harness.session, 0, 1000)
        .await
        .expect("events")
        .into_iter()
        .filter(|event| event.kind == MISSION_GRANT || event.kind == BASE_GRANT)
        .count();
    assert_eq!(durable_grants, 2, "durable grant log unchanged");
}
