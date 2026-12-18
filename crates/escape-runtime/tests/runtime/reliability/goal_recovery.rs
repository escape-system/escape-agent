//! Goal lifecycle recovery: follow-up user prompts reopen done/blocked goals and
//! boot recovery resumes interrupted active goals while skipping user stops.

use std::sync::Arc;

use escape_jobs::JobKind;
use escape_runtime::GoalTools;
use escape_store::{GoalPatch, NewMessage, NewSession};
use serde_json::json;

use super::helpers::{make_job_service, tool_ctx};
use crate::support::*;

#[tokio::test]
async fn user_followup_reopens_done_and_blocked_goals() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let tools = GoalTools::new(harness.runtime.clone()).registry();
    let goal_set = tools.get("goal_set").expect("goal_set");
    let ctx = tool_ctx(&harness, &harness.session);

    goal_set
        .execute(
            &ctx,
            json!({
                "objective": "finish refactor",
                "criteria": ["all tests green"]
            }),
        )
        .await
        .expect("goal_set");

    let first = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("goal");
    let first_id = first["id"].as_str().expect("id").to_owned();

    // Mark goal done as if agent prematurely closed it.
    harness
        .store
        .update_goal(
            &first_id,
            GoalPatch {
                status: Some("done".to_owned()),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("mark done");

    // Follow-up continuation prompt ("Devam et") reopens a new active goal epoch.
    harness
        .runtime
        .prepare_goal_for_user_prompt(&harness.session, "Devam et, eksik testleri bitir")
        .await;

    let reopened = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("reopened");
    assert_eq!(reopened["status"], "active");
    assert_ne!(reopened["id"].as_str().unwrap(), first_id);
    assert_eq!(reopened["objective"], "finish refactor");

    // Blocked goal also reactivates in place on any user prompt.
    let second_id = reopened["id"].as_str().unwrap().to_owned();
    harness
        .store
        .update_goal(
            &second_id,
            GoalPatch {
                status: Some("blocked".to_owned()),
                ..GoalPatch::default()
            },
        )
        .await
        .expect("mark blocked");
    harness
        .runtime
        .prepare_goal_for_user_prompt(&harness.session, "Here is the answer")
        .await;
    let resumed = harness
        .store
        .get_goal(&harness.session)
        .await
        .expect("get_goal")
        .expect("resumed");
    assert_eq!(resumed["id"], second_id);
    assert_eq!(resumed["status"], "active");
}

#[tokio::test]
async fn boot_recovery_resumes_interrupted_active_goal_and_skips_user_stopped() {
    let service = make_job_service();
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let now = escape_types::now_millis();

    // 1. Mark primary session busy as if it crashed mid-execution with an active goal.
    harness
        .store
        .append_message(NewMessage {
            id: "msg_crash_user".to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            data: json!({"text": "run mission", "time": {"created": now}}),
            time_created: now,
        })
        .await
        .unwrap();
    harness
        .store
        .mark_session_busy(&harness.session, now + 5)
        .await
        .unwrap();
    harness
        .store
        .set_goal(escape_store::NewGoal {
            id: "gol_crash_active".to_owned(),
            root_id: harness.session.clone(),
            objective: "finish work across restarts".to_owned(),
            criteria: vec!["tests pass".to_owned()],
            model: None,
            time_created: now,
        })
        .await
        .unwrap();

    // 2. Create a second root session that crashed only AFTER user stopped (`idleReason = "user"`).
    let stopped_root = "ses_user_stopped_root".to_owned();
    harness
        .store
        .create_session(NewSession {
            id: stopped_root.clone(),
            parent_id: None,
            project_id: "proj_test".to_owned(),
            directory: path(&harness.work),
            title: Some("stopped".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: now,
        })
        .await
        .unwrap();
    harness
        .store
        .mark_session_idle_with_reason(&stopped_root, now + 10, "interrupted", Some("user"))
        .await
        .unwrap();
    harness
        .store
        .set_goal(escape_store::NewGoal {
            id: "gol_user_stopped".to_owned(),
            root_id: stopped_root.clone(),
            objective: "do not resume after user stop".to_owned(),
            criteria: vec!["none".to_owned()],
            model: None,
            time_created: now,
        })
        .await
        .unwrap();

    let restarted = harness.restart().with_jobs(Arc::clone(&service));
    restarted.start().await.expect("boot start + recover");

    let jobs = service.jobs(None, true).await;
    assert!(
        jobs.iter().any(|j| {
            j.kind == JobKind::Prompt
                && j.label.as_deref() == Some("runtime:recovery_resume")
                && j.notify_session_id.as_deref() == Some(harness.session.as_str())
        }),
        "expected boot recovery resume job for active crashed goal: {jobs:?}"
    );
    assert!(
        !jobs
            .iter()
            .any(|j| { j.notify_session_id.as_deref() == Some(stopped_root.as_str()) }),
        "user-stopped root must never be auto-resumed: {jobs:?}"
    );
}
