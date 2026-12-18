//! Chain precedence and model-resolution policy: no-config fallback to parent,
//! explicit call/agent selection, retired chain entries, malformed policy refusal.

use std::sync::Arc;

use serde_json::json;

use super::helpers::{seed_usage, spawn_input};
use crate::support::*;

/// (g) No `models` section: the chooser keeps the historical resolution and the
/// result carries the parent model with no quota/rejectedModels noise.
#[tokio::test]
async fn no_models_config_keeps_the_historical_spawn_report() {
    let harness = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": true}}),
        None,
    )
    .await;
    // Usage far above any plausible budget: with no `models.quota` nothing may
    // be denied.
    seed_usage(&harness, "test", "alpha", 99.0).await;

    let result = subagent_tool(&harness, "subagent")
        .execute(&tool_context(&harness, &harness.session), spawn_input(true))
        .await
        .expect("no models config never refuses a spawn");
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["status"], "running");
    assert_eq!(metadata["model"]["providerID"], "test");
    assert_eq!(metadata["model"]["id"], "alpha");
    // The parent session model is the only candidate.
    assert_eq!(metadata["modelSource"], "parent");
    assert!(metadata.get("quota").is_none(), "{metadata}");
    assert!(metadata.get("rejectedModels").is_none(), "{metadata}");
    assert_eq!(
        child_sessions(&harness.store, &harness.session).await.len(),
        1
    );
}

/// `models.chain` does not override explicit `agents.<id>.model`,
/// `subagents.default_model`, or `parent` when `model:` is omitted.
#[tokio::test]
async fn chain_does_not_override_agent_or_parent_selection() {
    let harness = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({
            "models": {"chain": ["test/retired"]},
            "agents": {"general": {"model": "test/beta"}},
            "subagents": {"background_default": true, "default_model": "test/alpha"},
        }),
        None,
    )
    .await;
    let result = subagent_tool(&harness, "subagent")
        .execute(&tool_context(&harness, &harness.session), spawn_input(true))
        .await
        .expect("agent model wins without consulting models.chain");
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["model"]["id"], "beta");
    assert_eq!(metadata["modelSource"], "agent");
    assert!(
        metadata.get("rejectedModels").is_none(),
        "retired chain entry is never evaluated: {metadata}"
    );
}

/// An explicit `model:` call argument always wins, even when a retired chain
/// entry is present.
#[tokio::test]
async fn call_model_beats_a_chain_entry_the_catalog_cannot_run() {
    let harness = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/retired"]}}),
        None,
    )
    .await;
    let mut input = spawn_input(true);
    input["model"] = json!("test/beta");
    let result = subagent_tool(&harness, "subagent")
        .execute(&tool_context(&harness, &harness.session), input)
        .await
        .expect("the call model is usable, so the spawn succeeds");
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["model"]["id"], "beta");
    assert_eq!(
        metadata["modelSource"], "call",
        "an explicit call model always wins"
    );
    assert!(
        metadata.get("rejectedModels").is_none(),
        "the retired chain entry is never evaluated: {metadata}"
    );
}

/// When `model:` is omitted and `models.chain` contains retired entries, the
/// spawn still resolves cleanly to `parent` without spurious chain skips.
#[tokio::test]
async fn retired_chain_entry_is_ignored_when_model_is_omitted() {
    let harness = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/retired", "test/beta"]}}),
        None,
    )
    .await;
    let result = subagent_tool(&harness, "subagent")
        .execute(&tool_context(&harness, &harness.session), spawn_input(true))
        .await
        .expect("omitted model resolves to parent instead of chain");
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["model"]["id"], "alpha");
    assert_eq!(metadata["modelSource"], "parent");
    assert!(metadata.get("rejectedModels").is_none(), "{metadata}");
}

/// An explicit `model:` that the catalog does not know fails loudly instead of
/// silently falling back to `models.chain`, `agent`, or `parent`.
#[tokio::test]
async fn unknown_call_model_fails_loudly_without_fallback() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/beta"]}}),
        None,
    )
    .await;
    let mut input = spawn_input(true);
    input["model"] = json!("test/not-in-catalog");
    let error = subagent_tool(&harness, "subagent")
        .execute(&tool_context(&harness, &harness.session), input)
        .await
        .expect_err("explicit unknown call model must not fall back");
    assert!(
        error.message.contains("test/not-in-catalog") && error.message.contains("not_available"),
        "{}",
        error.message
    );
    assert!(
        child_sessions(&harness.store, &harness.session)
            .await
            .is_empty(),
        "failed explicit call model must not spawn a child"
    );
}

/// `model_unavailable` mid-turn does not automatically switch to `models.chain`.
#[tokio::test]
async fn model_unavailable_message_does_not_switch_models_mid_turn() {
    let message = "Claude Opus 4.6 is no longer available. Please switch to Claude Opus 5.5.";
    assert_eq!(
        escape_llm::classify_provider_message(message),
        escape_llm::FailureKind::ModelUnavailable,
        "the provider text classifies as a retired model"
    );
    let harness = Harness::new(
        vec![Script::Failure {
            kind: escape_llm::FailureKind::ModelUnavailable,
            message: message.to_owned(),
        }],
        Arc::new(AllowAll),
        json!({"models": {
            "chain": ["test/alpha", "test/beta"],
            "fallback": {"on": ["empty_response", "transport"], "max_hops": 2}
        }}),
        None,
    )
    .await;
    harness.prompt("hi").await;
    harness.wait_for_event("session.execution.failed").await;

    assert_eq!(harness.model.calls(), 1, "no fallback attempt");
    assert_eq!(harness.model.requests()[0].model.model.model_id, "alpha");
    assert_eq!(harness.sink.count("session.model.fallback"), 0);
}

/// Retired `models.chain` entries do not block or alter parent fallback-free
/// selection.
#[tokio::test]
async fn unusable_chain_entry_still_lets_parent_model_win() {
    let harness = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({"models": {"chain": ["test/missing"]}}),
        None,
    )
    .await;
    let result = subagent_tool(&harness, "subagent")
        .execute(&tool_context(&harness, &harness.session), spawn_input(true))
        .await
        .expect("parent model spawns cleanly");
    let metadata = result.metadata.expect("metadata");
    assert_eq!(metadata["modelSource"], "parent");
    assert_eq!(metadata["model"]["id"], "alpha");
}

/// A malformed `models` value refuses the spawn with the field name instead of
/// deciding on a half-read policy.
#[tokio::test]
async fn malformed_models_config_refuses_before_spawn() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"models": {"chain": "not-an-array"}}),
        None,
    )
    .await;
    let error = subagent_tool(&harness, "subagent")
        .execute(
            &tool_context(&harness, &harness.session),
            spawn_input(false),
        )
        .await
        .expect_err("a malformed policy must not pick a model");
    assert!(error.message.contains("models.chain"), "{}", error.message);
    assert!(
        child_sessions(&harness.store, &harness.session)
            .await
            .is_empty()
    );
}
