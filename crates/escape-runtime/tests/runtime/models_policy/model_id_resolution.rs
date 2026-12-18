//! Model identifier resolution: slash-containing and aliased upstream model IDs.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

/// Regression: models whose upstream `modelID` differs from `id` (or contains a
/// provider slash, like `nous/google/gemini-4-hydrogen` or an aliased
/// `nous/gemini-4-hydrogen`) must stay selectable by `subagent` and preserve
/// their catalog `id` when persisted and resolved on child turns.
#[tokio::test]
async fn nous_slash_and_aliased_models_resolve_in_subagent_and_turn() {
    let harness = Harness::new(
        vec![
            text_script("aliased nous ok"),
            text_script("direct nous ok"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    let mut catalog = harness.config.catalog.current().as_ref().clone();
    escape_llm::catalog::refresh::apply_builtin_providers(&mut catalog);
    catalog
        .apply_config(&json!({
            "nous": {
                "models": {
                    "gemini-4-hydrogen": {
                        "name": "Gemini 4 Hydrogen (via Nous)",
                        "modelID": "google/gemini-4-hydrogen",
                        "type": "chat",
                        "package": "@ai-sdk/openai-compatible"
                    }
                }
            }
        }))
        .expect("apply nous overlay");
    harness.config.catalog.replace(catalog);

    let tool = subagent_tool(&harness, "subagent");

    let alias_result = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "nous alias",
                "prompt": "work",
                "model": "nous/gemini-4-hydrogen",
                "background": false,
            }),
        )
        .await
        .expect("aliased nous model spawns and completes");
    let alias_meta = alias_result.metadata.expect("alias metadata");
    assert_eq!(alias_meta["model"]["providerID"], "nous");
    assert_eq!(alias_meta["model"]["id"], "gemini-4-hydrogen");

    let direct_result = tool
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "agent": "general",
                "description": "nous direct",
                "prompt": "work",
                "model": "nous/google/gemini-4-hydrogen",
                "background": false,
            }),
        )
        .await
        .expect("direct slash-id nous model spawns and completes");
    let direct_meta = direct_result.metadata.expect("direct metadata");
    assert_eq!(direct_meta["model"]["providerID"], "nous");
    assert_eq!(direct_meta["model"]["id"], "google/gemini-4-hydrogen");

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].model.model.id, "gemini-4-hydrogen");
    assert_eq!(requests[0].model.model_id(), "google/gemini-4-hydrogen");
    assert_eq!(requests[1].model.model.id, "google/gemini-4-hydrogen");
    assert_eq!(requests[1].model.model_id(), "google/gemini-4-hydrogen");
}
