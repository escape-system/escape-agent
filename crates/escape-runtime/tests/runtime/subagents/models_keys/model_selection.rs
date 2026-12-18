//! Explicit model resolution and fail-loudly behavior for unavailable models.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn subagent_model_override_resolves_and_unavailable_models_fail_before_spawn() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"subagents": {
            "background_default": true,
            "default_model": "test/alpha",
            "agents": {"general": {"model": "test/alpha"}},
        }}),
        None,
    )
    .await;
    let tool = subagent_tool(&harness, "subagent");
    tool.execute(
        &tool_context(&harness, &harness.session),
        json!({
            "agent": "general",
            "description": "modelled",
            "prompt": "work",
            "model": "test/alpha",
        }),
    )
    .await
    .expect("spawn with an available model");
    let children = child_sessions(&harness.store, &harness.session).await;
    assert_eq!(children.len(), 1);
    let session = harness
        .store
        .get_session(&children[0])
        .await
        .expect("session")
        .expect("exists");
    assert_eq!(session["model"]["providerID"], "test");
    assert_eq!(session["model"]["id"], "alpha");

    // An unknown explicit call model fails loudly instead of falling back to
    // agent/default/parent.
    let err = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "missing",
                "prompt": "work",
                "model": "test/missing",
            }),
        )
        .await
        .expect_err("an unavailable call model must fail loudly without fallback");
    assert!(
        err.message.contains("test/missing") && err.message.contains("not_available"),
        "{}",
        err.message
    );
    assert_eq!(
        child_sessions(&harness.store, &harness.session).await.len(),
        1,
        "failed explicit call model must not spawn a child"
    );
}
