//! Subagent retry lifecycle: a rate-limited child keeps its watcher and roster
//! barrier parked until the delayed retry finishes.

use std::sync::Arc;
use std::time::Duration;

use escape_jobs::{JobConfig, JobService};
use escape_llm::FailureKind;
use escape_runtime::SubagentTools;
use serde_json::json;

use super::helpers::{
    OkRunner, PromptWakeEvents, RetryTestClock, assert_child_retrying_in_roster,
    has_subagent_state, tool_ctx, wait_for_completed_subagent_wake, wait_for_retry_scheduled,
};
use crate::support::*;

#[tokio::test]
async fn subagent_retry_preserves_watcher_and_roster_until_completion() {
    let clock = RetryTestClock::new(1_000_000);
    let events = Arc::new(PromptWakeEvents::default());
    let service = Arc::new(JobService::new(
        JobConfig::default(),
        Arc::new(OkRunner),
        events.clone(),
        clock.clone(),
    ));
    let harness = Harness::new(
        vec![
            Script::Failure {
                kind: FailureKind::RateLimit,
                message: "HTTP 429 Too Many Requests".to_owned(),
            },
            text_script("worker recovered after retry"),
            text_script("parent received completed child"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));
    let _ = events.store.set(Arc::clone(&harness.store));
    let _ = events.runtime.set(runtime.clone());

    let tools = SubagentTools::new(runtime.clone()).registry();
    let spawn = tools.get("subagent").expect("subagent").clone();
    let roster = tools.get("roster").expect("roster").clone();
    let spawned = spawn
        .execute(
            &tool_ctx(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "transient rate-limited worker",
                "prompt": "finish task",
                "background": true,
            }),
        )
        .await
        .expect("spawn child");
    let child_id = spawned.metadata.expect("meta")["sessionID"]
        .as_str()
        .expect("child id")
        .to_owned();

    runtime
        .wait_idle(&child_id, IDLE_WAIT)
        .await
        .expect("child parked on retry");
    wait_for_retry_scheduled(&harness, &child_id).await;

    tokio::time::sleep(Duration::from_millis(80)).await;
    let parent_msgs = harness.messages().await;
    assert!(
        !has_subagent_state(&parent_msgs, &child_id, "cancelled"),
        "pending retry must not fire premature <subagent state=\"cancelled\">: {parent_msgs:?}"
    );
    assert_child_retrying_in_roster(&roster, &harness, &child_id).await;

    let wait_runtime = runtime.clone();
    let wait_ctx = tool_ctx(&harness, &harness.session);
    let wait_task = tokio::spawn(async move {
        SubagentTools::new(wait_runtime)
            .registry()
            .get("roster")
            .expect("roster")
            .execute(&wait_ctx, json!({"wait_all": true, "wait_seconds": 10}))
            .await
    });
    tokio::time::sleep(Duration::from_millis(80)).await;
    assert!(
        !wait_task.is_finished(),
        "roster(wait_all=true) must stay parked while child has a pending retry"
    );

    clock.advance(15_000);
    assert_eq!(service.tick_due().await, 1);

    let wait_res = tokio::time::timeout(EVENT_WAIT, wait_task)
        .await
        .expect("wait_all finishes after retry succeeds")
        .expect("join ok")
        .expect("roster wait_all ok");
    let final_meta = wait_res.metadata.expect("final meta");
    assert_eq!(
        final_meta["counts"]["busy"],
        json!(0),
        "meta={final_meta:?}"
    );
    assert_eq!(
        final_meta["counts"]["interrupted"],
        json!(0),
        "meta={final_meta:?}"
    );
    assert_eq!(
        final_meta["counts"]["completed"],
        json!(1),
        "meta={final_meta:?}"
    );

    wait_for_completed_subagent_wake(&harness, &child_id).await;
    let _ = runtime.wait_idle(&harness.session, IDLE_WAIT).await;
}
