//! Box tool output/metadata contract: metadata never carries box bodies and
//! empty write bodies are rejected without creating a row.

use std::sync::Arc;

use escape_runtime::BoxTools;
use serde_json::json;

use super::helpers::run_tool;
use crate::support::*;

#[tokio::test]
async fn tool_metadata_never_carries_box_bodies() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    let sentinel = "BOX_BODY_SENTINEL_9f3c";
    run_tool(
        &harness,
        &harness.session,
        "box_write",
        json!({"key": "secret", "content": sentinel, "description": "body leak probe"}),
    )
    .await
    .expect("write");

    let tools = BoxTools::new(harness.runtime.clone()).registry();
    for (name, input) in [
        ("box_list", json!({})),
        (
            "box_write",
            json!({"key": "secret", "content": sentinel, "append": true}),
        ),
        ("box_read", json!({"key": "secret"})),
    ] {
        let result = tools
            .get(name)
            .unwrap_or_else(|| panic!("{name} is registered"))
            .execute(&tool_context(&harness, &harness.session), input)
            .await
            .unwrap_or_else(|error| panic!("{name}: {error}"));
        let metadata = result.metadata.expect("metadata");
        assert!(
            !metadata.to_string().contains(sentinel),
            "{name} metadata leaks the box body: {metadata}"
        );
        if name == "box_read" {
            assert!(
                result.output.unwrap_or_default().contains(sentinel),
                "box_read output still carries the body"
            );
        }
    }
}

#[tokio::test]
async fn an_empty_box_body_is_rejected() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    for input in [
        json!({"key": "blank", "content": "   \n\t "}),
        json!({"key": "blank", "content": "", "append": true}),
    ] {
        let error = run_tool(&harness, &harness.session, "box_write", input)
            .await
            .expect_err("an empty body is rejected");
        assert!(error.to_string().contains("empty"), "{error}");
    }
    assert!(
        harness
            .store
            .get_box(&harness.session, "blank", true)
            .await
            .expect("read")
            .is_none(),
        "a rejected write must not create a row"
    );
}
