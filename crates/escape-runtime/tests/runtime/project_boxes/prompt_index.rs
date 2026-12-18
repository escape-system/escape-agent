//! Project-box prompt index: root-only injection, mid-turn deletion and
//! tree-scope freshness across steps.

use std::sync::Arc;

use escape_store::{NewSession, WriteBox};
use serde_json::json;

use super::helpers::{request_contains, seed_project_box};
use crate::support::*;

#[tokio::test]
async fn project_box_index_appears_only_on_root_at_epoch_start_without_body_or_subagent_leak() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "subagent",
                "call_sub",
                json!({
                    "description": "child check",
                    "prompt": "read project box architecture and report",
                    "background": false,
                    "expectation": expectation()
                }),
            ),
            text_script("child finished without auto project box injection"),
            text_script("root done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    // Seed another project and ensure its boxes stay isolated.
    harness
        .store
        .create_session(NewSession {
            id: "ses_other_project".to_owned(),
            parent_id: None,
            project_id: "prj_other_isolated".to_owned(),
            directory: "/tmp/other-prj".to_owned(),
            title: Some("other".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("other session");
    seed_project_box(
        &harness,
        "prj_other_isolated",
        "foreign-secret",
        "Other project note",
        "FOREIGN_PROJECT_BODY",
    )
    .await;
    seed_project_box(
        &harness,
        "prj_runtime_test",
        "architecture",
        "Workspace crate ownership and SQLite WAL rules",
        "SECRET_PROJECT_BODY_ONLY_ON_DEMAND",
    )
    .await;

    harness.prompt("delegate check").await;

    let requests = harness.model.requests();
    assert!(
        requests.len() >= 3,
        "expected root + child + root follow-up"
    );

    // Root turn receives the project box index & description only, never the body.
    let root_sys = &requests[0].system;
    assert!(
        root_sys[1].contains("<boxes scope=\"project\" project=\"prj_runtime_test\">"),
        "{}",
        root_sys[1]
    );
    assert!(
        root_sys[1].contains(
            "- [project] architecture (34 chars) — Workspace crate ownership and SQLite WAL rules"
        ),
        "{}",
        root_sys[1]
    );
    assert!(
        !root_sys[1].contains("SECRET_PROJECT_BODY_ONLY_ON_DEMAND"),
        "project box body must never be inlined: {}",
        root_sys[1]
    );
    assert!(
        !root_sys[1].contains("foreign-secret"),
        "other project box leaked: {}",
        root_sys[1]
    );

    // Child subagent (depth=1) does NOT get `<boxes scope="project">` auto-injected.
    let child_sys = requests[1].system.join("\n");
    assert!(
        !child_sys.contains("<boxes scope=\"project\""),
        "subagent should not receive project boxes automatically: {child_sys}"
    );
    assert!(!child_sys.contains("Workspace crate ownership"));
}

#[tokio::test]
async fn mid_turn_project_box_delete_immediately_drops_from_next_step_without_tail_spam() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "box_delete",
                "call_del",
                json!({
                    "key": "stale-claim",
                    "scope": "project",
                    "expectation": expectation()
                }),
            ),
            text_script("deleted stale project box"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness
        .store
        .write_box_scoped(
            WriteBox {
                project_id: Some("prj_runtime_test".to_owned()),
                scope: Some("project".to_owned()),
                key: "stale-claim".to_owned(),
                description: Some("Old unverified heuristic".to_owned()),
                content: "Apply old_align.max(16) unconditionally.".to_owned(),
                ..WriteBox::default()
            },
            false,
        )
        .await
        .expect("seed project box");

    harness.prompt("verify and delete stale box").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests[0].system[1].contains("stale-claim"),
        "step 0 starts with project box index"
    );
    assert!(
        !requests[1].system.join("\n").contains("stale-claim"),
        "step 1 must immediately drop deleted project box from system prefix: {:?}",
        requests[1].system
    );
    // Notice step 1 contains the tool result from call_del (which says Box `stale-claim` deleted),
    // so check specifically that NO `<system-reminder>` or user injection repeats stale-claim.
    let has_stale_user_injection = requests[1].messages.iter().any(|msg| {
        msg.role == escape_llm::Role::User
            && msg.content.iter().any(|part| match part {
                escape_llm::ContentPart::Text { text } => {
                    text.contains("<system-reminder>") && text.contains("stale-claim")
                }
                _ => false,
            })
    });
    assert!(
        !has_stale_user_injection,
        "deleted project box must never emit or repeat <system-reminder>"
    );
}

#[tokio::test]
async fn mid_turn_tree_box_write_and_delete_stay_fresh_across_steps() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "box_write",
                "call_w",
                json!({
                    "key": "scratch",
                    "content": "temporary step note",
                    "description": "Step scratchpad",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "box_delete",
                "call_d",
                json!({
                    "key": "scratch",
                    "expectation": expectation()
                }),
            ),
            text_script("done cleanly"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness
        .prompt("write then delete box inside one turn")
        .await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 3);
    // Step 1 sees the newly written `scratch` box in the tail supplement.
    assert!(
        request_contains(&requests[1], "- [stable] scratch"),
        "step 1 should see mid-turn tree box write in epoch supplement"
    );
    // After step 1 deletes `scratch`, step 2 has NO `<system-reminder>` for `scratch`.
    let step2_has_reminder = requests[2].messages.iter().any(|msg| {
        msg.role == escape_llm::Role::User
            && msg.content.iter().any(|part| match part {
                escape_llm::ContentPart::Text { text } => {
                    text.contains("<system-reminder>") && text.contains("scratch")
                }
                _ => false,
            })
    });
    assert!(
        !step2_has_reminder,
        "step 2 must not re-inject deleted tree box in tail supplement"
    );
}
