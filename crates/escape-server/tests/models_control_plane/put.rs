use axum::http::{Method, StatusCode};
use escape_server::router;
use serde_json::{Value, json};

use crate::support::{harness, row, send};

#[tokio::test]
async fn put_unknown_ref_is_400_invalid_request_and_writes_nothing() {
    let harness = harness(json!({}), None).await;
    let global_file = harness.global_file.clone();
    let app = router(harness.state);

    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"notes": {"test/alpha": "kept"}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let before = std::fs::read(&global_file).unwrap();

    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"chain": ["nope/missing"]})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["_tag"], "InvalidRequestError");
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("invalid_model: nope/missing"),
        "{body}"
    );
    assert_eq!(body["model"], "nope/missing");
    assert_eq!(
        std::fs::read(&global_file).unwrap(),
        before,
        "a rejected patch must not touch the file"
    );
}

#[tokio::test]
async fn put_valid_writes_models_and_quota_change_preserves_notes() {
    let harness = harness(json!({}), None).await;
    let global_file = harness.global_file.clone();
    let app = router(harness.state);

    let (status, headers, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"notes": {"test/alpha": "written first"}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The change is live: no restart banner, and the reload hint names what was
    // applied. `PATCH /api/experimental/config` still requires a restart.
    assert!(
        headers.get("x-escape-restart").is_none(),
        "PUT /api/config/models must not ask for a restart: {headers:?}"
    );
    assert_eq!(headers.get("x-escape-config-reloaded").unwrap(), "models");
    assert_eq!(headers.get("cache-control").unwrap(), "no-store");

    let on_disk: Value = jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(&global_file).unwrap(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap();
    assert_eq!(on_disk["models"]["notes"]["test/alpha"], "written first");

    // Only `quota` changes: the note written above must survive the deep merge.
    let (status, headers, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"quota": {"default": {"maxCostUsd": 5.0, "maxRequests": 100}}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(headers.get("x-escape-restart").is_none(), "{headers:?}");
    assert_eq!(headers.get("x-escape-config-reloaded").unwrap(), "models");

    let on_disk: Value = jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(&global_file).unwrap(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap();
    assert_eq!(
        on_disk["models"]["notes"]["test/alpha"], "written first",
        "deep merge dropped the previous note: {on_disk}"
    );
    assert_eq!(on_disk["models"]["quota"]["default"]["max_cost_usd"], 5.0);
    assert_eq!(on_disk["models"]["quota"]["default"]["max_requests"], 100);
    assert_eq!(body["data"]["quota"]["default"]["maxCostUsd"], 5.0);
}

#[tokio::test]
async fn put_chain_over_the_cap_is_400_and_writes_nothing() {
    let harness = harness(json!({}), None).await;
    let global_file = harness.global_file.clone();
    let app = router(harness.state);

    let chain: Vec<String> = (0..17).map(|_| "test/alpha".to_owned()).collect();
    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"chain": chain})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["_tag"], "InvalidRequestError");
    assert!(
        body["message"]
            .as_str()
            .unwrap()
            .contains("the limit is 16"),
        "{body}"
    );
    assert!(
        !global_file.exists(),
        "a rejected patch must not create the config file"
    );
}

#[tokio::test]
async fn put_then_get_reflects_the_new_models_block_without_restart() {
    // The loaded ConfigService is a startup snapshot and there is no watcher,
    // so the GET must read the written document: the UI re-fetches the
    // registry right after a save and must not see the PRE-PUT block.
    let harness = harness(json!({}), None).await;
    let app = router(harness.state.clone());

    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({
            "chain": ["test/beta", "test/alpha"],
            "fallback": {"on": ["transport", "quota"], "maxHops": 1},
            "quota": {"reservePercent": 0, "default": {"maxRequests": 40}}
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["chain"], json!(["test/beta", "test/alpha"]));

    // No restart: the writer published the committed block to the live
    // `ConfigService` cell, which is exactly what the runtime re-reads per
    // spawn. Asserting the CELL (not just the echo) is the no-restart proof.
    let cell = harness.state.config().expect("config").models_section();
    assert_eq!(
        cell["chain"],
        json!(["test/beta", "test/alpha"]),
        "the config cell must hold the PUT block without a restart: {cell}"
    );

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["chain"],
        json!(["test/beta", "test/alpha"]),
        "GET must reflect the PUT without a restart: {body}"
    );
    assert_eq!(
        body["data"]["fallback"],
        json!({"on": ["transport", "quota"], "maxHops": 1}),
        "{body}"
    );
    assert_eq!(body["data"]["quota"]["reservePercent"], 0, "{body}");
    assert_eq!(
        body["data"]["quota"]["default"]["maxRequests"], 40,
        "{body}"
    );
    assert_eq!(
        row(&body, "alpha")["quota"]["maxRequests"],
        40,
        "the default quota applies to every model: {body}"
    );
}

#[tokio::test]
async fn put_writes_integer_reserve_percent_that_the_runtime_parser_accepts() {
    let harness = harness(json!({}), None).await;
    let global_file = harness.global_file.clone();
    let app = router(harness.state);

    // The old writer persisted this as `10.0`. `escape-runtime`'s `parse_quota`
    // reads the field with an integer reader, got `None` for the float, emitted
    // `ModelsConfigError::ReservePercent`, and `prepare.rs` turned that into a
    // hard failure for EVERY subagent spawn. A saved quota must therefore be
    // written as an integer, and a float body from an older client must be
    // normalized rather than persisted verbatim.
    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"quota": {"reservePercent": 10.0, "windowHours": 5.0}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let on_disk: Value = jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(&global_file).unwrap(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap();
    let quota = &on_disk["models"]["quota"];
    let reserve = &quota["reserve_percent"];
    assert_eq!(
        reserve.as_u64(),
        Some(10),
        "reserve_percent must serialize as an integer: {on_disk:#}"
    );
    assert!(
        reserve.as_f64().is_some_and(|value| value.fract() == 0.0),
        "reserve_percent must have no fractional part: {reserve}"
    );
    assert_eq!(
        quota["window_hours"].as_u64(),
        Some(5),
        "window_hours must serialize as an integer: {on_disk:#}"
    );

    // An integer body keeps the same integer spelling.
    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"quota": {"reservePercent": 25}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let on_disk: Value = jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(&global_file).unwrap(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap();
    assert_eq!(
        on_disk["models"]["quota"]["reserve_percent"].as_u64(),
        Some(25)
    );
}

#[tokio::test]
async fn put_notes_only_preserves_the_existing_chain() {
    let harness = harness(json!({}), None).await;
    let global_file = harness.global_file.clone();
    let app = router(harness.state.clone());

    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"chain": ["test/beta", "test/alpha"]})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"notes": {"test/alpha": "kept"}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        body["data"]["chain"],
        json!(["test/beta", "test/alpha"]),
        "a notes-only patch must deep-merge, not replace: {body}"
    );

    let (status, _, body) = send(&app, Method::GET, "/api/models/registry", None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["chain"], json!(["test/beta", "test/alpha"]));
    assert_eq!(row(&body, "alpha")["note"], "kept", "{body}");

    let on_disk: Value = jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(&global_file).unwrap(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap();
    assert_eq!(
        on_disk["models"]["chain"],
        json!(["test/beta", "test/alpha"]),
        "deep merge dropped the chain: {on_disk:#}"
    );
}

#[tokio::test]
async fn put_null_deletes_note_and_chain_and_rejects_invalid_fallback_or_negative_quota() {
    let harness = harness(json!({}), None).await;
    let global_file = harness.global_file.clone();
    let app = router(harness.state.clone());

    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({
            "notes": { "test/alpha": "temporary note" },
            "chains": { "heavy": ["test/beta"] }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(row(&body, "alpha")["note"], "temporary note");
    assert_eq!(body["data"]["chains"]["heavy"], json!(["test/beta"]));

    // Clear note and remove chains.heavy with explicit JSON null.
    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({
            "notes": { "test/alpha": null },
            "chains": { "heavy": null }
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(row(&body, "alpha").get("note").is_none(), "{body}");
    assert!(
        body["data"].get("chains").is_none() || body["data"]["chains"].get("heavy").is_none(),
        "chains.heavy must be removed: {body}"
    );
    let on_disk: Value = jsonc_parser::parse_to_serde_value(
        &std::fs::read_to_string(&global_file).unwrap(),
        &jsonc_parser::ParseOptions::default(),
    )
    .unwrap();
    assert!(on_disk["models"]["notes"].get("test/alpha").is_none());
    assert!(on_disk["models"]["chains"].get("heavy").is_none());

    // Invalid fallback class, maxHops > 5, negative maxCostUsd, and negative maxRequests must return 400.
    for bad in [
        json!({"fallback": {"on": ["auth"]}}),
        json!({"fallback": {"maxHops": 9}}),
        json!({"quota": {"default": {"maxCostUsd": -1.0}}}),
        json!({"quota": {"default": {"maxRequests": -5}}}),
    ] {
        let (status, _, err_body) =
            send(&app, Method::PUT, "/api/config/models", Some(bad), None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{err_body}");
    }

    // Clearing one quota field with null preserves the sibling cap.
    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"quota": {"models": {"test/alpha": {"maxCostUsd": 5.0, "maxRequests": 10}}}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, _, body) = send(
        &app,
        Method::PUT,
        "/api/config/models",
        Some(json!({"quota": {"models": {"test/alpha": {"maxCostUsd": null}}}})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        row(&body, "alpha")["quota"].get("maxCostUsd").is_none(),
        "{body}"
    );
    assert_eq!(row(&body, "alpha")["quota"]["maxRequests"], 10, "{body}");
}
