use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{harness, row, seed, send};

#[tokio::test]
async fn quota_limited_when_requests_cap_is_exceeded_but_cost_is_not() {
    // The spawn resolver refuses on EITHER cap. With a generous cost cap and an
    // exhausted request cap the registry must report `limited`, not "healthy".
    let harness = harness(
        json!({"quota": {"reserve_percent": 0, "default": {"max_requests": 2, "max_cost_usd": 1000.0}}}),
        None,
    )
    .await;
    let store = harness.state.store().unwrap().clone();
    let assistant = |id: &str| {
        json!({
            "model": {"providerID": "test", "id": id},
            "tokens": {"input": 1, "output": 1, "reasoning": 0},
            "cost": 0.01,
            "time": {"created": escape_types::now_millis()}
        })
    };
    seed(
        &store,
        "ses_models_quota",
        &[
            ("msg_q1".to_owned(), assistant("alpha")),
            ("msg_q2".to_owned(), assistant("alpha")),
            ("msg_q3".to_owned(), assistant("alpha")),
        ],
    )
    .await;
    let app = router(harness.state);

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let quota = &row(&body, "alpha")["quota"];
    assert_eq!(quota["maxRequests"], 2, "{quota}");
    assert_eq!(quota["usedRequests"], 3, "{quota}");
    assert_eq!(
        quota["limited"], true,
        "3/2 requests must be limited despite the untouched cost cap: {quota}"
    );
    assert_eq!(quota["remainingPercent"], 0.0, "{quota}");
}

#[tokio::test]
async fn quota_remaining_percent_is_the_minimum_of_cost_and_requests() {
    // cost 50% used, requests 80% used, reserve 0 -> the tighter cap wins (20).
    let harness = harness(
        json!({"quota": {"reserve_percent": 0, "default": {"max_requests": 5, "max_cost_usd": 2.0}}}),
        None,
    )
    .await;
    let store = harness.state.store().unwrap().clone();
    let assistant = |cost: f64| {
        json!({
            "model": {"providerID": "test", "id": "alpha"},
            "tokens": {"input": 1, "output": 1, "reasoning": 0},
            "cost": cost,
            "time": {"created": escape_types::now_millis()}
        })
    };
    seed(
        &store,
        "ses_models_min",
        &[
            ("msg_m1".to_owned(), assistant(0.25)),
            ("msg_m2".to_owned(), assistant(0.25)),
            ("msg_m3".to_owned(), assistant(0.25)),
            ("msg_m4".to_owned(), assistant(0.25)),
        ],
    )
    .await;
    let app = router(harness.state);

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let quota = &row(&body, "alpha")["quota"];
    assert_eq!(quota["usedCostUsd"], 1.0, "{quota}");
    assert_eq!(quota["usedRequests"], 4, "{quota}");
    assert_eq!(
        quota["remainingPercent"], 20.0,
        "min(cost 50%, requests 20%) = 20: {quota}"
    );
    assert_eq!(quota["limited"], false, "{quota}");
}
