use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{harness, seed, send};

#[tokio::test]
async fn usage_models_rolls_up_assistant_messages_cost_desc() {
    let harness = harness(json!({}), None).await;
    let store = harness.state.store().unwrap().clone();
    let assistant =
        |provider: &str, id: &str, input: i64, output: i64, reasoning: i64, cost: f64| {
            json!({
                "model": {"providerID": provider, "id": id},
                "tokens": {"input": input, "output": output, "reasoning": reasoning},
                "cost": cost,
                "time": {"created": escape_types::now_millis()}
            })
        };
    seed(
        &store,
        "ses_models_a",
        &[
            (
                "msg_a1".to_owned(),
                assistant("test", "alpha", 10, 5, 0, 0.4),
            ),
            (
                "msg_a2".to_owned(),
                assistant("test", "alpha", 20, 5, 1, 0.6),
            ),
            (
                "msg_b1".to_owned(),
                assistant("test", "beta", 100, 200, 7, 2.0),
            ),
            (
                "msg_u1".to_owned(),
                json!({"type": "user", "time": {"created": escape_types::now_millis()}}),
            ),
        ],
    )
    .await;
    let app = router(harness.state);

    let (status, _, body) = send(
        &app,
        Method::GET,
        "/api/experimental/usage/models?days=7",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["windowDays"], 7);
    let rows = body["data"]["models"].as_array().unwrap();
    assert_eq!(rows.len(), 2, "non-assistant rows are skipped: {body}");

    assert_eq!(rows[0]["id"], "beta", "cost-desc order: {body}");
    assert_eq!(rows[0]["providerID"], "test");
    assert_eq!(rows[0]["requests"], 1);
    assert_eq!(rows[0]["tokensInput"], 100);
    assert_eq!(rows[0]["tokensOutput"], 200);
    assert_eq!(rows[0]["tokensReasoning"], 7);
    assert_eq!(rows[0]["costUsd"], 2.0);

    assert_eq!(rows[1]["id"], "alpha");
    assert_eq!(rows[1]["requests"], 2);
    assert_eq!(rows[1]["tokensInput"], 30);
    assert_eq!(rows[1]["tokensOutput"], 10);
    assert_eq!(rows[1]["tokensReasoning"], 1);
    assert_eq!(rows[1]["costUsd"], 1.0);
}

#[tokio::test]
async fn usage_models_clamps_days_window() {
    let harness = harness(json!({}), None).await;
    let app = router(harness.state);

    let (status, _, body) = send(
        &app,
        Method::GET,
        "/api/experimental/usage/models?days=0",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["windowDays"], 1);

    let (status, _, body) = send(
        &app,
        Method::GET,
        "/api/experimental/usage/models?days=999",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["windowDays"], 90);
}
