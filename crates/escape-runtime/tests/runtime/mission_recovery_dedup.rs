//! Boot recovery de-duplication: a durable inbox row (or the active-goal
//! recovery job) resumes the session/mission without a second mission
//! continuation, and the inbox is delivered exactly once
//! (`docs/34-mission-runtime.md` §5.1.4).

use std::sync::Arc;

use escape_jobs::{JobKind, JobState};
use escape_store::{Delivery, NewInbox};
use serde_json::json;

use crate::mission_recovery_helpers::*;
use crate::support::*;

fn has_label<'a>(jobs: &'a [escape_jobs::Job], label: &str) -> Vec<&'a escape_jobs::Job> {
    jobs.iter()
        .filter(|job| job.kind == JobKind::Prompt && job.label.as_deref() == Some(label))
        .collect()
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn boot_inbox_delivery_is_exactly_once_and_suppresses_duplicate_mission_resume() {
    let harness = Harness::new(
        vec![text_script("inbox handled")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("inbox mission"))
        .await
        .expect("mission");
    let checkpoint = harness
        .runtime
        .write_checkpoint(&harness.session, "turn.settle", Some(1))
        .await
        .expect("checkpoint");
    let now = escape_types::now_millis();
    harness
        .store
        .enqueue(NewInbox {
            id: "msg_crash_inbox".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({
                "text": "resume from durable inbox",
                "time": {"created": now}
            }),
            delivery: Delivery::Steer,
        })
        .await
        .expect("inbox row");
    harness
        .store
        .mark_session_busy(&harness.session, now + 10)
        .await
        .expect("simulated crash");

    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_job_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start runtime");

    let jobs = service.jobs(None, true).await;
    assert!(
        has_label(&jobs, "runtime:mission_resume").is_empty(),
        "pending inbox already resumes the mission; no duplicate continuation: {jobs:?}"
    );
    assert!(
        harness
            .store
            .list_deliveries(&mission.id, 10)
            .await
            .expect("deliveries")
            .is_empty(),
        "skipped recovery must not consume a resume delivery key"
    );

    wait_for("inbox turn answer", || async {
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
                                    .is_some_and(|text| text.contains("inbox handled"))
                        })
                    })
        })
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("inbox turn settles");

    assert_eq!(harness.model.calls(), 1, "one turn from the inbox row");
    let messages = harness.messages().await;
    let promoted = messages
        .iter()
        .filter(|message| {
            message.get("id").and_then(|value| value.as_str()) == Some("msg_crash_inbox")
        })
        .count();
    assert_eq!(promoted, 1, "inbox message promoted once");
    assert_eq!(
        harness.delivery_count("msg_crash_inbox"),
        1,
        "inbox delivered exactly once"
    );
    let synthetics = messages
        .iter()
        .filter(|message| message.get("type").and_then(|value| value.as_str()) == Some("synthetic"))
        .count();
    assert_eq!(synthetics, 0, "no duplicate mission recovery prompt");

    assert!(
        harness
            .store
            .get_mission(&mission.id)
            .await
            .expect("mission query")
            .is_some(),
        "mission row preserved"
    );
    assert!(
        harness
            .store
            .latest_checkpoint(&mission.id)
            .await
            .expect("checkpoint query")
            .is_some(),
        "checkpoint preserved: {}",
        checkpoint.id.as_str()
    );
}

#[tokio::test]
async fn active_goal_recovery_prevents_duplicate_mission_continuation() {
    let harness = Harness::new(
        vec![text_script("goal recovery continued")],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let mission = harness
        .runtime
        .ensure_active_mission(&harness.session, Some("goal linked mission"))
        .await
        .expect("mission");
    harness
        .runtime
        .write_checkpoint(&harness.session, "turn.settle", Some(4))
        .await
        .expect("checkpoint");
    let now = escape_types::now_millis();
    harness
        .store
        .set_goal(escape_store::NewGoal {
            id: "gol_recovery_active".to_owned(),
            root_id: harness.session.clone(),
            objective: "finish mission".to_owned(),
            criteria: vec!["verified".to_owned()],
            model: None,
            time_created: now,
        })
        .await
        .expect("goal");
    harness
        .store
        .mark_session_busy(&harness.session, now + 10)
        .await
        .expect("simulated crash");

    let events = Arc::new(PromptWakeEvents::default());
    let clock = TestClock::new(1_000_000);
    let service = make_job_service(Arc::clone(&events), Arc::clone(&clock));
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    events.attach(&harness.store, &runtime);
    runtime.start().await.expect("start runtime");

    let jobs = service.jobs(None, true).await;
    let goal_resumes = has_label(&jobs, "runtime:recovery_resume");
    assert_eq!(goal_resumes.len(), 1, "active goal recovery job: {jobs:?}");
    assert!(
        matches!(goal_resumes[0].state, JobState::Scheduled { .. }),
        "{:?}",
        goal_resumes[0].state
    );
    assert!(
        has_label(&jobs, "runtime:mission_resume").is_empty(),
        "active-goal recovery already resumes the root; no duplicate mission prompt: {jobs:?}"
    );
    assert!(
        harness
            .store
            .list_deliveries(&mission.id, 10)
            .await
            .expect("deliveries")
            .is_empty(),
        "skipped mission recovery consumes no delivery key"
    );

    clock.advance(2_000);
    assert_eq!(service.tick_due().await, 1);
    wait_for("goal recovery answer", || async {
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
                                    .is_some_and(|text| text.contains("goal recovery continued"))
                        })
                    })
        })
    })
    .await;
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("resumed turn settles");
    assert_eq!(harness.model.calls(), 1);
    let messages = harness.messages().await;
    let synthetics: Vec<_> = messages
        .iter()
        .filter(|message| message.get("type").and_then(|value| value.as_str()) == Some("synthetic"))
        .collect();
    assert_eq!(synthetics.len(), 1, "exactly one recovery prompt delivered");
    assert!(messages.iter().all(|message| {
        !message
            .get("text")
            .and_then(|value| value.as_str())
            .is_some_and(|text| text.contains("Mission ") && text.contains("was active"))
    }));
}
