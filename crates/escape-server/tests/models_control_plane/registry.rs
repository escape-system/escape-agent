use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::json;

use crate::support::{harness, large_harness, row, seed, send};

#[tokio::test]
async fn registry_applies_hidden_favorite_and_note() {
    let harness = harness(
        json!({
            "hidden": ["test/beta"],
            "favorites": ["test/alpha"],
            "notes": {"test/alpha": "flat-rate tier"},
            "quota": {"default": {"max_cost_usd": 5.0}}
        }),
        None,
    )
    .await;
    let app = router(harness.state);
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let alpha = row(&body, "alpha");
    assert_eq!(alpha["providerID"], "test");
    assert_eq!(alpha["favorite"], true);
    assert_eq!(alpha["visible"], true);
    assert_eq!(alpha["note"], "flat-rate tier");
    // `usage` is sparse: no assistant message was seeded, so the row has none.
    // The window the rollup would cover still rides on the top-level echo.
    assert_eq!(body["data"]["usage"]["windowHours"], 120);
    assert!(
        alpha.get("usage").is_none(),
        "a model with no usage rows omits `usage`: {alpha}"
    );
    assert_eq!(alpha["quota"]["maxCostUsd"], 5.0);

    let beta = row(&body, "beta");
    assert_eq!(beta["visible"], false, "hidden: {beta}");
    assert_eq!(beta["favorite"], false);
    assert!(
        beta.get("note").is_none(),
        "note omitted when absent: {beta}"
    );
}

#[tokio::test]
async fn registry_usage_window_follows_the_quota_window() {
    // `models.quota.window_hours` is the rolling window the usage rollup is
    // compared against, so the echo must report the window it actually used
    // instead of a hardcoded 120.
    let configured = harness(json!({"quota": {"window_hours": 5}}), None).await;
    let app = router(configured.state);

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["usage"]["windowHours"], 5);
    assert_eq!(body["data"]["quota"]["windowHours"], 5);
    // The window the per-model rollup covers is reported on the top-level echo;
    // a model with no rows has no `usage` object to carry it.
    assert!(
        row(&body, "alpha").get("usage").is_none(),
        "no seeded usage means no per-model usage: {body}"
    );

    // Without a configured quota window the documented 120 h default applies.
    let defaults = harness(json!({}), None).await;
    let app = router(defaults.state);
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["usage"]["windowHours"], 120);
}

/// The registry must stay inside the documented budget: < 200 KB for 700
/// models (`docs/15-performance.md`, contract-v2 P0-E).
#[tokio::test]
async fn registry_body_for_700_models_is_under_200_kb() {
    let harness = large_harness(700, json!({})).await;
    let app = router(harness.state);

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["data"]["models"].as_array().unwrap().len(),
        700,
        "the fixture must actually produce 700 rows"
    );

    let bytes = serde_json::to_vec(&body).unwrap().len();
    assert!(
        bytes < 200 * 1024,
        "registry body is {bytes} bytes, over the 200 KB budget"
    );

    // The saving comes from sparse `usage`: 700 rows with no events must emit
    // none of them, and the top-level window echo must still be present.
    for model in body["data"]["models"].as_array().unwrap() {
        assert!(
            model.get("usage").is_none(),
            "a model with no usage rows must omit `usage`: {model}"
        );
    }
    assert_eq!(body["data"]["usage"]["windowHours"], 120);
}

/// `?usage=0` skips the rollup for the first paint, so every per-model `usage`
/// object is omitted — including a model that really has rows. The default and
/// `?usage=1` keep the sparse rollup: a model with rows carries `usage`, a model
/// without rows omits it.
#[tokio::test]
async fn usage_query_parameter_controls_the_per_model_rollup() {
    let harness = harness(json!({}), None).await;
    let store = harness.state.store().unwrap().clone();
    seed(
        &store,
        "ses_usage_param",
        &[(
            "msg_u1".to_owned(),
            json!({
                "model": {"providerID": "test", "id": "alpha"},
                "tokens": {"input": 10, "output": 5, "reasoning": 0},
                "cost": 0.25,
                "time": {"created": escape_types::now_millis()}
            }),
        )],
    )
    .await;
    let app = router(harness.state);

    // Default (no parameter): the model with rows keeps `usage`, the one without
    // rows omits it. Both are sparse, never zero-filled.
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let alpha = row(&body, "alpha");
    assert_eq!(alpha["usage"]["requests"], 1, "{alpha}");
    assert_eq!(alpha["usage"]["windowHours"], 120, "{alpha}");
    assert_eq!(alpha["usage"]["costUsd"], 0.25, "{alpha}");
    assert!(
        row(&body, "beta").get("usage").is_none(),
        "a zero-usage model must omit `usage`: {body}"
    );

    // `?usage=0`: no per-model usage at all, but the quota rollup still ran.
    let (status, _, body) = send(
        &app,
        Method::GET,
        "/api/models/registry?usage=0",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    for model in body["data"]["models"].as_array().unwrap() {
        assert!(
            model.get("usage").is_none(),
            "`?usage=0` must omit `usage` for every model: {model}"
        );
    }
    assert_eq!(
        body["data"]["usage"]["windowHours"], 120,
        "the window echo is not part of the per-model rollup: {body}"
    );

    // `?usage=1` is the explicit full-body form.
    let (status, _, body) = send(
        &app,
        Method::GET,
        "/api/models/registry?usage=1",
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(row(&body, "alpha")["usage"]["requests"], 1, "{body}");
}

/// `fallbackDisabled` lists only the opt-in classes an explicit
/// `models.fallback.on` switched off, and is omitted once nothing is missing.
///
/// The recovery classes (`rate_limit`, `quota`) advance the chain whatever the
/// document says, so they can never appear in the list. The default set is
/// complete, so a document without `models.fallback` omits the field entirely.
#[tokio::test]
async fn fallback_disabled_lists_only_the_opted_out_classes() {
    // An explicit `on` naming both opt-in classes switches nothing off.
    let opted_in = harness(
        json!({"fallback": {"on": ["empty_response", "transport"]}}),
        None,
    )
    .await;
    let app = router(opted_in.state);
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["fallback"]["on"],
        json!(["empty_response", "transport"])
    );
    assert!(
        body["data"].get("fallbackDisabled").is_none(),
        "a complete opt-in set disables nothing: {body}"
    );

    // Naming only the recovery classes switches both opt-in classes off, in
    // `models.fallback.on` payload order.
    let recovery_only = harness(json!({"fallback": {"on": ["rate_limit", "quota"]}}), None).await;
    let app = router(recovery_only.state);
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["fallbackDisabled"],
        json!(["empty_response", "transport"]),
        "only the opt-in classes can be switched off: {body}"
    );

    // Naming all four leaves nothing disabled: the field is absent, never `[]`.
    let all_four = harness(
        json!({"fallback": {"on": ["empty_response", "transport", "rate_limit", "quota"]}}),
        None,
    )
    .await;
    let app = router(all_four.state);
    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        body["data"].get("fallbackDisabled").is_none(),
        "an all-four set disables nothing: {body}"
    );
    assert_eq!(
        body["data"]["fallback"]["on"].as_array().unwrap().len(),
        4,
        "the raw configured list round-trips: {body}"
    );
}
