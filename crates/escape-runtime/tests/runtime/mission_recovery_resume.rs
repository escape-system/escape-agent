//! Mission crash recovery: resume from the latest committed checkpoint without
//! replaying committed tool calls, one continuation per `(mission, checkpoint)`,
//! idempotency across restarts and the bounded crash-loop cap
//! (`docs/34-mission-runtime.md` §5.1.4).

use std::sync::Arc;

use escape_jobs::{JobKind, JobState};
use escape_store::NewPlanNode;
use serde_json::json;

use crate::mission_recovery_helpers::*;
use crate::support::*;

fn mission_resume_jobs(jobs: &[escape_jobs::Job]) -> Vec<&escape_jobs::Job> {
    jobs.iter()
        .filter(|job| {
            job.kind == JobKind::Prompt && job.label.as_deref() == Some("runtime:mission_resume")
        })
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn crash_restart_resumes_mission_from_checkpoint_without_replaying_tools() {
    let harness = Harness::new(
        vec![
            named_tool_script("read", "call_read", json!({"path": "hello.txt"})),
            text_script("read done"),
            text_script("mission resumed and finished"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    harness.prompt("build the mission runtime").await;
    assert_eq!(harness.model.calls(), 2);
    let mission = harness
        .store
        .active_mission(&harness.session)
        .await
        .expect("active mission query")
        .expect("active mission created");
    assert_eq!(mission.status, "active");

    let node = harness
        .runtime
        .upsert_plan_node(NewPlanNode {
            id: "pln_recovery_node".to_owned(),
            mission_id: mission.id.clone(),
            title: "verify recovery".to_owned(),
            status: "in_progress".to_owned(),
            depends_on: Vec::new(),
            owner_session_id: Some(harness.session.clone()),
            parent_id: None,
            created: None,
        })
        .await
        .expect("plan node");
    let checkpoint = harness
        .runtime
        .write_checkpoint(&harness.session, "turn.settle", Some(3))
        .await
        .expect("explicit checkpoint");
    harness
        .store
        .mark_session_busy(&harness.session, escape_types::now_millis() + 10)
        .await
        .expect("simulated crash");

    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_job_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start runtime");

    let jobs = service.jobs(None, true).await;
    let resumes = mission_resume_jobs(&jobs);
    assert_eq!(
        resumes.len(),
        1,
        "exactly one mission continuation: {jobs:?}"
    );
    let resume = resumes[0];
    assert_eq!(
        resume.notify_session_id.as_deref(),
        Some(harness.session.as_str())
    );
    assert_eq!(
        resume.owner_session.as_deref(),
        Some(harness.session.as_str())
    );
    assert!(
        matches!(resume.state, JobState::Scheduled { .. }),
        "continuation must be delayed: {:?}",
        resume.state
    );
    let prompt = resume.prompt.as_deref().unwrap_or_default();
    assert!(prompt.contains(&mission.id), "{prompt}");
    assert!(prompt.contains(checkpoint.id.as_str()), "{prompt}");
    assert!(prompt.contains("verify recovery"), "{prompt}");

    let key = format!("resume:{}:{}", mission.id, checkpoint.id.as_str());
    assert!(
        resume.reason.as_deref().unwrap_or_default().contains(&key),
        "{:?}",
        resume.reason
    );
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

    // The recovery checkpoint is written with the stable anchor, never used as
    // the key source itself.
    let latest = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("latest checkpoint query")
        .expect("recovery checkpoint");
    assert_eq!(latest.trigger, "recovery");
    assert_eq!(latest.state["trigger"], "recovery");
    assert_eq!(latest.step, Some(3));
    assert_ne!(latest.id.as_str(), checkpoint.id.as_str());

    // Rehydrated plan node stays intact.
    let nodes = harness
        .store
        .list_plan_nodes(&mission.id)
        .await
        .expect("plan nodes");
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].id, node.id);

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
                                    .is_some_and(|text| {
                                        text.contains("mission resumed and finished")
                                    })
                        })
                    })
        })
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("resumed turn settles");

    let requests = harness.model.requests();
    assert_eq!(
        requests.len(),
        3,
        "initial tool step, initial text, resumed turn"
    );
    let resumed_request = &requests[2];
    assert!(
        crate::support::request_contains(resumed_request, &mission.id),
        "recovery prompt reaches the model"
    );
    assert!(crate::support::request_contains(
        resumed_request,
        "verify recovery"
    ));
    let has_tool_result = resumed_request.messages.iter().any(|message| {
        message.content.iter().any(|part| match part {
            escape_llm::ContentPart::ToolResult { content, .. } => content.contains("hello world"),
            _ => false,
        })
    });
    assert!(
        has_tool_result,
        "durable tool result is replayed into the resumed turn"
    );

    let messages = harness.messages().await;
    let tool_parts: Vec<_> = messages
        .iter()
        .filter_map(|message| message.get("content").and_then(|c| c.as_array()))
        .flatten()
        .filter(|part| part.get("type").and_then(|value| value.as_str()) == Some("tool"))
        .collect();
    assert_eq!(
        tool_parts.len(),
        1,
        "committed tool call is not re-executed"
    );
    assert_eq!(
        tool_parts[0]
            .pointer("/state/status")
            .and_then(|value| value.as_str()),
        Some("completed")
    );

    let synthetic: Vec<_> = messages
        .iter()
        .filter(|message| {
            message.get("type").and_then(|value| value.as_str()) == Some("synthetic")
                && message
                    .get("text")
                    .and_then(|value| value.as_str())
                    .is_some_and(|text| text.contains("[Server Restart Recovery]"))
        })
        .collect();
    assert_eq!(synthetic.len(), 1, "one recovery prompt message");
    let synthetic_id = synthetic[0]["id"].as_str().expect("synthetic id");
    assert_eq!(
        harness.delivery_count(synthetic_id),
        1,
        "continuation delivered exactly once"
    );
    assert_eq!(
        synthetic[0]
            .pointer("/metadata/source")
            .and_then(|value| value.as_str()),
        Some("runtime:mission_resume")
    );
    assert_eq!(
        mission_resume_jobs(&service.jobs(None, true).await).len(),
        1
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn second_restart_keeps_single_continuation_and_cap_blocks_crash_loop() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("idempotent resume"))
        .await
        .expect("mission");
    let checkpoint = harness
        .runtime
        .write_checkpoint(&harness.session, "turn.settle", Some(2))
        .await
        .expect("checkpoint");
    harness
        .store
        .mark_session_busy(&harness.session, escape_types::now_millis() + 10)
        .await
        .expect("first crash");

    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_job_service(Arc::clone(&events), Arc::clone(&clock));
    let first = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &first);
    first.start().await.expect("first start");
    let jobs = service.jobs(None, true).await;
    let resumes = mission_resume_jobs(&jobs);
    assert_eq!(resumes.len(), 1);
    let job_id = resumes[0].id.clone();
    let key = format!("resume:{}:{}", mission.id, checkpoint.id.as_str());
    let latest = harness
        .store
        .latest_checkpoint(&mission.id)
        .await
        .expect("checkpoint query")
        .expect("recovery checkpoint");
    assert_eq!(latest.trigger, "recovery");
    assert_ne!(latest.id.as_str(), checkpoint.id.as_str());

    // Crash again before the continuation fires: the recovery checkpoint must
    // not become the resume key source and the delivery claim blocks a second
    // continuation.
    assert!(
        service
            .cancel(&job_id)
            .await
            .expect("cancel scheduled resume")
    );
    harness
        .store
        .mark_session_busy(&harness.session, escape_types::now_millis() + 20)
        .await
        .expect("second crash");
    let second = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &second);
    second.start().await.expect("second start");
    let jobs_after = service.jobs(None, true).await;
    assert_eq!(
        mission_resume_jobs(&jobs_after).len(),
        1,
        "second restart must not enqueue another continuation: {jobs_after:?}"
    );
    let deliveries = harness
        .store
        .list_deliveries(&mission.id, 50)
        .await
        .expect("deliveries");
    assert_eq!(deliveries.len(), 1);
    assert_eq!(deliveries[0].idempotency_key, key);
    let checkpoints = harness
        .store
        .checkpoints_for_session(&harness.session, 20)
        .await
        .expect("checkpoints");
    assert_eq!(
        checkpoints
            .iter()
            .filter(|checkpoint| checkpoint.trigger == "recovery")
            .count(),
        1,
        "skipped restart writes no extra recovery checkpoint"
    );

    // Crash-loop cap: three existing resume claims stop further scheduling and
    // block the mission.
    for index in 1..=2 {
        let claim = format!("resume:{}:cap-{index}", mission.id);
        assert!(
            harness
                .store
                .claim_delivery(
                    &claim,
                    &mission.id,
                    "out",
                    Some(&harness.session),
                    "cap",
                    escape_types::now_millis(),
                )
                .await
                .expect("claim")
        );
    }
    assert_eq!(
        harness
            .store
            .count_delivery_prefix(&format!("resume:{}:", mission.id))
            .await
            .expect("prefix count"),
        3
    );
    harness
        .store
        .mark_session_busy(&harness.session, escape_types::now_millis() + 30)
        .await
        .expect("third crash");
    let third = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &third);
    third.start().await.expect("third start");
    assert_eq!(
        mission_resume_jobs(&service.jobs(None, true).await).len(),
        1,
        "cap prevents another continuation"
    );
    let blocked = harness
        .store
        .get_mission(&mission.id)
        .await
        .expect("mission query")
        .expect("mission exists");
    assert_eq!(blocked.status, "blocked");
    let ledger = harness
        .store
        .mission_events(&mission.id, 0, 200)
        .await
        .expect("mission events");
    assert!(
        ledger
            .iter()
            .any(|event| event.kind == "mission.status.changed" && event.data["to"] == "blocked"),
        "{:?}",
        ledger
            .iter()
            .map(|event| event.kind.clone())
            .collect::<Vec<_>>()
    );
}
