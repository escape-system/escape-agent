//! Goal verification gate: unverified tree code mutations block `goal_complete`
//! until a linked passing job clears the mutation record.

use std::sync::Arc;
use std::time::Duration;

use escape_jobs::{JobKind, JobState, NewJob};
use escape_runtime::GoalTools;
use serde_json::json;

use super::helpers::{make_job_service, tool_ctx};
use crate::support::*;

#[tokio::test]
async fn goal_complete_blocks_unverified_tree_mutations_until_passing_job() {
    let service = make_job_service();
    let harness = Harness::new(
        vec![
            // Write a Rust code file inside workspace (no tests run yet).
            named_tool_script(
                "write",
                "call_write_code",
                json!({
                    "path": "src/widget.rs",
                    "content": "pub fn widget() -> i32 { 1 }\n",
                    "expectation": expectation()
                }),
            ),
            text_script("wrote src/widget.rs"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_jobs(Arc::clone(&service));

    let goal_tools = GoalTools::new(runtime.clone()).registry();
    let goal_set = goal_tools.get("goal_set").expect("goal_set");
    let goal_complete = goal_tools.get("goal_complete").expect("goal_complete");
    let goal_status = goal_tools.get("goal_status").expect("goal_status");
    let ctx = tool_ctx(&harness, &harness.session);

    goal_set
        .execute(
            &ctx,
            json!({
                "objective": "implement widget cleanly",
                "criteria": ["widget compiles and passes tests"]
            }),
        )
        .await
        .expect("goal_set");

    // Run turn that writes `src/widget.rs` (on restarted runtime with `jobs` bound).
    harness.enqueue("write widget").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    // Calling goal_complete BEFORE verification fails with VerificationRequiredError.
    let err = goal_complete
        .execute(&ctx, json!({ "evidence": ["call_write_code"] }))
        .await
        .expect_err("goal_complete must reject unverified code mutations");
    assert!(
        err.to_string().contains("VerificationRequiredError")
            && err.to_string().contains("src/widget.rs"),
        "expected unverified mutation error, got: {err}"
    );

    // Enqueue and complete a verification job on `service` for this session.
    let job_id = service
        .enqueue(
            "cargo:test".to_owned(),
            NewJob {
                kind: JobKind::Command,
                command: "cargo test -p widget".to_owned(),
                cwd: harness.work.clone(),
                priority: 0,
                owner_session: Some(harness.session.clone()),
                notify_session_id: Some(harness.session.clone()),
                notify_on_finish: false,
                prompt: None,
                reason: None,
                label: None,
                tree_rev: None,
                depends_on: Vec::new(),
                hold: false,
                schedule: None,
            },
        )
        .await
        .expect("enqueue verification job");
    let finished = service
        .wait(&job_id, Duration::from_secs(5))
        .await
        .expect("wait verification job");
    assert!(matches!(finished.state, JobState::Succeeded { exit: 0 }));

    // Append message id so observer/goal status also sees evidence & linked jobs.
    let status_out = goal_status
        .execute(&ctx, json!({}))
        .await
        .expect("goal_status");
    let status_text = status_out.output.unwrap_or_default();
    assert!(
        status_text.contains("linkedJobs") && status_text.contains("cargo test -p widget"),
        "{status_text}"
    );

    // Ensure verification cleared `unverified_mutations`.
    let (_, unverified) = runtime.collect_tree_goal_linkage(&harness.session).await;
    assert!(
        unverified.is_empty(),
        "passing verification job should clear unverified mutations: {unverified:?}"
    );
}
