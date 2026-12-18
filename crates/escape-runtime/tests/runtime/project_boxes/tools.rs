//! Unified box tool registration and project-scope write/search/read round trip.

use std::sync::Arc;

use escape_store::BoxQuery;
use serde_json::json;

use super::helpers::{request_contains, request_tool_result};
use crate::support::*;

#[tokio::test]
async fn no_memory_tools_or_auto_scribe_in_runtime() {
    let scribe = FakeScribe::new("[]");
    let prompts = Arc::clone(&scribe);
    let harness = Harness::new(
        vec![text_script("done")],
        Arc::new(AllowAll),
        json!({"memory": {"auto_scribe": true}}),
        None,
    )
    .await
    .attach_scribe(scribe);

    harness.prompt("hello").await;

    let request = &harness.model.requests()[0];
    assert!(
        !request
            .tools
            .iter()
            .any(|tool| tool.name.starts_with("memory_")),
        "legacy memory_* tools must not be registered"
    );
    assert!(
        request.tools.iter().any(|tool| tool.name == "box_write"),
        "unified box_* tools must be registered"
    );
    assert!(
        prompts.prompts.lock().expect("prompts").is_empty(),
        "turn-end auto_scribe must never run"
    );
}

#[tokio::test]
async fn box_write_search_and_read_work_on_project_scope_through_registry() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "box_write",
                "call_write",
                json!({
                    "key": "build-lane",
                    "scope": "project",
                    "description": "Build lane configuration and port notes",
                    "content": "The build lane is quiet-river on port 9091.",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "box_search",
                "call_search",
                json!({
                    "query": "quiet-river",
                    "scope": "project",
                    "expectation": expectation()
                }),
            ),
            named_tool_script(
                "box_read",
                "call_read",
                json!({
                    "key": "build-lane",
                    "scope": "project",
                    "expectation": expectation()
                }),
            ),
            text_script("stored searched and read"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;

    harness.prompt("save build lane note").await;

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 4);
    assert!(request_tool_result(&requests[2], 1).contains("[project] build-lane"));
    assert!(
        request_tool_result(&requests[3], 2)
            .contains("The build lane is quiet-river on port 9091.")
    );
    // Mid-epoch creation should not emit tail `<system-reminder>` spam for project boxes.
    assert!(
        !request_contains(&requests[1], "<boxes scope=\"project\">"),
        "project box writes do not emit tail <system-reminder>"
    );

    let page = harness
        .store
        .list_boxes(BoxQuery {
            project_id: Some("prj_runtime_test".to_owned()),
            scope: Some("project".to_owned()),
            ..BoxQuery::default()
        })
        .await
        .expect("list project boxes");
    assert_eq!(page.items.len(), 1);
    assert_eq!(page.items[0]["key"], "build-lane");
}
