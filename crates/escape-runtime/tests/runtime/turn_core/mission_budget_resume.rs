//! Hard step-limit exhaustion (`docs/34-mission-runtime.md` §5.4.1): durable
//! `step_limit` checkpoint plus an idempotent, bounded continuation prompt
//! scheduled through `mission_delivery`, or a visible yield when no conveyor is
//! attached / the cap is reached.

use std::sync::Arc;

use escape_jobs::{JobKind, JobState};
use escape_store::NewPlanNode;
use serde_json::json;

use crate::mission_recovery_helpers::{PromptWakeEvents, TestClock, make_job_service, wait_for};
use crate::support::*;

async fn mission_with_plan(harness: &Harness, node_id: &str) -> escape_store::MissionRow {
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("mission hard cap"))
        .await
        .expect("active mission");
    harness
        .runtime
        .upsert_plan_node(NewPlanNode {
            id: node_id.to_owned(),
            mission_id: mission.id.clone(),
            title: "finish the hard-cap task".to_owned(),
            status: "in_progress".to_owned(),
            depends_on: Vec::new(),
            owner_session_id: Some(harness.session.clone()),
            parent_id: None,
            created: None,
        })
        .await
        .expect("plan node");
    mission
}

fn continuation_jobs(jobs: &[escape_jobs::Job]) -> Vec<&escape_jobs::Job> {
    jobs.iter()
        .filter(|job| {
            job.kind == JobKind::Prompt && job.label.as_deref() == Some("runtime:mission_resume")
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn hard_cap_checkpoint_schedules_idempotent_continuation_and_resumes() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_0",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("budget exhausted"),
            text_script("resumed after step limit"),
        ],
        Arc::new(AllowAll),
        json!({"agents": {"engineer": {"steps": 2}}}),
        None,
    )
    .await;
    let mission = mission_with_plan(&harness, "pln_resume_node").await;

    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_job_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.runtime.clone().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);

    harness.prompt("exhaust the hard cap").await;
    assert_eq!(harness.model.calls(), 3);
    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session row")
        .expect("session exists");
    assert_eq!(session["outcome"], "step_limit");

    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("step_limit checkpoint");
    assert_eq!(checkpoint.trigger, "step_limit");
    assert_eq!(checkpoint.step, Some(2));
    assert_eq!(checkpoint.state["trigger"], "step_limit");
    assert!(
        checkpoint.state["plan"]["nodes"]
            .as_array()
            .is_some_and(|nodes| nodes.iter().any(|node| node["id"] == "pln_resume_node")),
        "checkpoint carries the open plan node: {}",
        checkpoint.state
    );
    let checkpoints = harness
        .store
        .checkpoints_for_session(&harness.session, 32)
        .await
        .expect("checkpoints");
    assert!(
        checkpoints.iter().all(|row| row.trigger != "turn.settle"),
        "a step-limited turn writes only the step_limit checkpoint, not turn.settle"
    );

    let jobs = service.jobs(None, true).await;
    let continuations = continuation_jobs(&jobs);
    assert_eq!(continuations.len(), 1, "one continuation job: {jobs:?}");
    let continuation = continuations[0];
    assert_eq!(continuation.kind, JobKind::Prompt);
    assert_eq!(
        continuation.owner_session.as_deref(),
        Some(harness.session.as_str())
    );
    assert_eq!(
        continuation.notify_session_id.as_deref(),
        Some(harness.session.as_str())
    );
    assert!(
        matches!(continuation.state, JobState::Scheduled { .. }),
        "continuation is scheduled with a delay: {:?}",
        continuation.state
    );
    let key = format!("continue:{}:{}", mission.id, checkpoint.id.as_str());
    assert!(
        continuation
            .reason
            .as_deref()
            .unwrap_or_default()
            .contains(&key),
        "{:?}",
        continuation.reason
    );
    let prompt = continuation.prompt.as_deref().unwrap_or_default();
    assert!(prompt.contains(&mission.id), "{prompt}");
    assert!(prompt.contains(checkpoint.id.as_str()), "{prompt}");
    assert!(prompt.contains("pln_resume_node"), "{prompt}");
    assert!(prompt.contains("Resume"), "{prompt}");

    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 50)
        .await
        .expect("deliveries");
    assert!(
        deliveries.iter().any(|row| {
            row.idempotency_key == key
                && row.direction == "out"
                && row.ref_id == checkpoint.id.as_str()
                && row.session_id.as_deref() == Some(harness.session.as_str())
        }),
        "{deliveries:?}"
    );

    clock.advance(2_000);
    assert_eq!(service.tick_due().await, 1, "continuation fires once");
    wait_for("resumed assistant answer", || async {
        harness.messages().await.iter().any(|message| {
            message.get("type").and_then(|value| value.as_str()) == Some("assistant")
                && message
                    .get("content")
                    .and_then(|content| content.as_array())
                    .is_some_and(|parts| {
                        parts.iter().any(|part| {
                            part.get("type").and_then(|value| value.as_str()) == Some("text")
                                && part
                                    .get("text")
                                    .and_then(|value| value.as_str())
                                    .is_some_and(|text| text.contains("resumed after step limit"))
                        })
                    })
        })
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("resumed turn settles");

    assert_eq!(harness.model.calls(), 4, "resumed turn reached the model");
    assert_eq!(
        continuation_jobs(&service.jobs(None, true).await).len(),
        1,
        "the resumed turn must not schedule a duplicate continuation"
    );
    let deliveries_after = harness
        .store
        .list_deliveries(&mission.id, 50)
        .await
        .expect("deliveries");
    assert_eq!(
        deliveries_after.len(),
        1,
        "continuation delivery is claimed exactly once: {deliveries_after:?}"
    );
    let checkpoints_after = harness
        .store
        .checkpoints_for_session(&harness.session, 32)
        .await
        .expect("checkpoints");
    assert_eq!(
        checkpoints_after
            .iter()
            .filter(|row| row.trigger == "step_limit")
            .count(),
        1,
        "only the exhausted turn wrote a step_limit checkpoint"
    );
    assert_eq!(
        checkpoints_after
            .iter()
            .filter(|row| row.trigger == "turn.settle")
            .count(),
        1,
        "the resumed turn settled normally"
    );
    let session = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("session row")
        .expect("session exists");
    assert_eq!(session["outcome"], "succeeded");
}

#[tokio::test]
async fn step_limit_continuation_is_bounded_and_yields_visibly_at_the_cap() {
    let harness = Harness::new(
        vec![
            tool_script(
                "call_0",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            tool_script(
                "call_1",
                json!({"path": "hello.txt", "expectation": expectation()}),
            ),
            text_script("budget exhausted"),
        ],
        Arc::new(AllowAll),
        json!({"agents": {"engineer": {"steps": 2}}}),
        None,
    )
    .await;
    let mission = mission_with_plan(&harness, "pln_bounded").await;
    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_job_service(Arc::clone(&events), Arc::clone(&clock));
    let _runtime = harness.runtime.clone().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &harness.runtime);
    for index in 0..3 {
        let key = format!("continue:{}:seed_{index}", mission.id);
        let claimed = harness
            .store
            .claim_delivery(
                &key,
                &mission.id,
                "out",
                Some(&harness.session),
                "chk_seed",
                escape_types::now_millis(),
            )
            .await
            .expect("seed delivery");
        assert!(claimed);
    }

    harness.prompt("exhaust the bounded cap").await;

    assert_eq!(harness.model.calls(), 3);
    let step_limit = harness.sink.data("session.execution.step_limit");
    assert_eq!(step_limit.len(), 1);
    assert_eq!(step_limit[0]["steps"], 2);
    let checkpoint = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("step_limit checkpoint");
    assert_eq!(checkpoint.trigger, "step_limit");
    assert!(
        continuation_jobs(&service.jobs(None, true).await).is_empty(),
        "the bounded continuation cap must not schedule another job"
    );
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 50)
        .await
        .expect("deliveries");
    assert_eq!(
        deliveries.len(),
        3,
        "the capped path claims no extra delivery: {deliveries:?}"
    );
}
