//! Quota denial policy in the spawn chooser: fail-loud exhaustion, reserve
//! boundaries, and request-count budgets.

use std::sync::Arc;

use escape_store::NewMessage;
use serde_json::json;

use super::helpers::{seed_usage, spawn_input};
use crate::support::*;

/// NO-USABLE-CANDIDATE: every active candidate is denied by quota, so the error
/// names the denied candidate with its source (`test/alpha (denied, parent)`).
#[tokio::test]
async fn no_usable_candidate_names_every_skip() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"models": {
            "chain": ["test/retired"],
            "quota": {
                "reserve_percent": 0,
                "window_hours": 5,
                "default": {"max_cost_usd": 5.0}
            }
        }}),
        None,
    )
    .await;
    seed_usage(&harness, "test", "alpha", 5.0).await;

    let error = subagent_tool(&harness, "subagent")
        .execute(
            &tool_context(&harness, &harness.session),
            spawn_input(false),
        )
        .await
        .expect_err("no usable candidate must not spawn");
    assert!(
        error.message.contains("test/alpha (denied, parent)"),
        "names the reference, reason and source: {}",
        error.message
    );
    assert!(
        child_sessions(&harness.store, &harness.session)
            .await
            .is_empty(),
        "no child session is created"
    );
}

/// (e) Every candidate denied: the tool error names each model and its reason,
/// and no child session exists. No `chain` is configured here on purpose: the
/// quota must also cover the inherited parent model.
#[tokio::test]
async fn quota_exhausted_for_every_candidate_fails_loudly() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"models": {
            "quota": {
                "reserve_percent": 10,
                "window_hours": 5,
                "default": {"max_cost_usd": 5.0}
            }
        }}),
        None,
    )
    .await;
    // 4.80 spent against a 5.00 budget with a 10% reserve => usable 4.50.
    seed_usage(&harness, "test", "alpha", 4.80).await;

    let error = subagent_tool(&harness, "subagent")
        .execute(
            &tool_context(&harness, &harness.session),
            spawn_input(false),
        )
        .await
        .expect_err("an exhausted candidate list must not spawn");
    assert!(
        error.message.contains("test/alpha"),
        "names the denied model: {}",
        error.message
    );
    assert!(
        error.message.contains("quota_cost 4.80/4.50"),
        "names the reason: {}",
        error.message
    );
    assert!(
        child_sessions(&harness.store, &harness.session)
            .await
            .is_empty(),
        "no child session is created"
    );
}

/// (f) Exactly at the reserve boundary the model is denied; one cent below it is
/// still spawnable.
#[tokio::test]
async fn reserve_threshold_denies_at_the_boundary_and_allows_below_it() {
    let quota = json!({
        "reserve_percent": 10,
        "window_hours": 5,
        "default": {"max_cost_usd": 5.0}
    });

    let below = Harness::new(
        vec![text_script("child final")],
        Arc::new(AllowAll),
        json!({"models": {"quota": quota.clone()}}),
        None,
    )
    .await;
    // 4.49 < 4.50 usable: still spawnable.
    seed_usage(&below, "test", "alpha", 4.49).await;
    let result = subagent_tool(&below, "subagent")
        .execute(&tool_context(&below, &below.session), spawn_input(true))
        .await
        .expect("below the reserve the candidate is usable");
    let metadata = result.metadata.expect("metadata");
    let snapshot = metadata.get("quota").expect("quota snapshot");
    assert_eq!(snapshot["providerID"], "test");
    assert_eq!(snapshot["windowHours"], 5);
    assert_eq!(snapshot["limited"], false);
    // Remaining percent must reflect usable budget (4.50 after 10% reserve), not gross 5.00.
    let expected_pct = ((4.50_f64 - 4.49_f64) / 4.50_f64) * 100.0;
    let actual_pct = snapshot["remainingPercent"]
        .as_f64()
        .expect("remainingPercent");
    assert!(
        (actual_pct - expected_pct).abs() < 1e-6,
        "expected usable remainingPercent {expected_pct}, got {actual_pct}"
    );

    let boundary = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"models": {"quota": quota}}),
        None,
    )
    .await;
    seed_usage(&boundary, "test", "alpha", 4.50).await;
    let error = subagent_tool(&boundary, "subagent")
        .execute(
            &tool_context(&boundary, &boundary.session),
            spawn_input(false),
        )
        .await
        .expect_err("at the reserve boundary the model is exhausted");
    assert!(
        error.message.contains("quota_cost 4.50/4.50"),
        "{}",
        error.message
    );
    assert!(
        child_sessions(&boundary.store, &boundary.session)
            .await
            .is_empty()
    );
}

/// A request-count budget denies on the same reserve arithmetic.
#[tokio::test]
async fn request_budget_denies_when_the_window_is_used_up() {
    let harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"models": {
            "quota": {"reserve_percent": 0, "window_hours": 5,
                      "default": {"max_requests": 3}}
        }}),
        None,
    )
    .await;
    // `seed_usage` writes one row; two more reach the 3-request budget.
    seed_usage(&harness, "test", "alpha", 0.0).await;
    for index in 0..2 {
        harness
            .store
            .append_message(NewMessage {
                id: format!("msg_seed_extra_{index}"),
                session_id: harness.session.clone(),
                kind: "assistant".to_owned(),
                data: json!({
                    "model": { "providerID": "test", "id": "alpha" },
                    "cost": 0.0,
                    "tokens": { "input": 1, "output": 1, "reasoning": 0 },
                }),
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("seed request");
    }
    let error = subagent_tool(&harness, "subagent")
        .execute(
            &tool_context(&harness, &harness.session),
            spawn_input(false),
        )
        .await
        .expect_err("the request budget is spent");
    assert!(
        error.message.contains("quota_requests 3/3"),
        "{}",
        error.message
    );
}
