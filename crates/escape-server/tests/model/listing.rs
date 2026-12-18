use std::collections::BTreeSet;

use axum::body::Body;
use axum::http::header::CONTENT_TYPE;
use axum::http::{Request, StatusCode};
use escape_server::router;
use tower::ServiceExt;

use crate::support::{call, harness, ids};

#[tokio::test]
async fn absent_catalog_is_503_on_every_route() {
    let harness = harness(Some("test/alpha"), false).await;
    let app = router(harness.state);

    for uri in [
        "/api/model",
        "/api/model/default",
        "/api/provider",
        "/api/provider/test",
    ] {
        let (status, body) = call(&app, uri).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        let body = body.unwrap();
        assert_eq!(body["_tag"], "ServiceUnavailableError", "{uri}");
        assert_eq!(body["message"], "model catalog not loaded", "{uri}");
    }
}

#[tokio::test]
async fn models_use_the_location_envelope_and_filter_types() {
    let harness = harness(Some("test/alpha"), true).await;
    let app = router(harness.state);

    let (status, body) = call(&app, "/api/model").await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    assert!(body["location"]["project"]["id"].is_string());
    let models = body["data"].as_array().unwrap();
    assert_eq!(
        models.len(),
        5,
        "configured, credentialed and env-backed providers only"
    );
    let expected: BTreeSet<String> = ["other", "test", "third"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(ids(models, "providerID"), expected);

    let alpha = models
        .iter()
        .find(|model| model["id"] == "alpha")
        .expect("alpha listed");
    assert_eq!(alpha["modelID"], "alpha");
    assert_eq!(alpha["providerID"], "test");
    assert_eq!(alpha["name"], "Alpha");
    assert_eq!(alpha["type"], "chat");
    assert_eq!(alpha["capabilities"]["tools"], true);
    assert!(alpha["variants"].is_array());
    assert!(alpha["time"]["released"].is_i64());
    assert_eq!(alpha["limit"]["context"], 100_000);

    let (status, body) = call(&app, "/api/model?types=chat").await;
    assert_eq!(status, StatusCode::OK);
    let models = body.unwrap()["data"].as_array().unwrap().len();
    assert_eq!(models, 4);

    let (status, body) = call(&app, "/api/model?types=chat&types=image").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"].as_array().unwrap().len(), 5);

    let (status, body) = call(&app, "/api/model?types=CHAT,image").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"].as_array().unwrap().len(), 5);

    let (status, body) = call(&app, "/api/model?types=video").await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.unwrap()["data"].as_array().unwrap().is_empty());
}

#[tokio::test]
async fn providers_list_only_available_providers() {
    let harness = harness(Some("test/alpha"), true).await;
    let app = router(harness.state);

    let (status, body) = call(&app, "/api/provider").await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    let providers = body["data"].as_array().unwrap();
    assert_eq!(providers.len(), 3);
    let expected: BTreeSet<String> = ["other", "test", "third"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    assert_eq!(ids(providers, "id"), expected);
    let test = providers
        .iter()
        .find(|provider| provider["id"] == "test")
        .unwrap();
    assert_eq!(test["name"], "Test Provider");
    assert_eq!(test["activation"], "auto");
    assert!(test["package"].is_string());

    let (status, body) = call(&app, "/api/provider/other").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"]["name"], "Other Provider");

    let (status, body) = call(&app, "/api/provider/third").await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body.unwrap()["data"]["name"], "Third Provider");
}

#[tokio::test]
async fn unknown_or_unavailable_provider_is_404() {
    let harness = harness(Some("test/alpha"), true).await;
    let app = router(harness.state);

    for id in ["nope", "off"] {
        let (status, body) = call(&app, &format!("/api/provider/{id}")).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        let body = body.unwrap();
        assert_eq!(body["_tag"], "ProviderNotFoundError", "{id}");
        assert_eq!(body["providerID"], id, "{id}");
    }
}

#[tokio::test]
async fn disabled_provider_models_are_hidden() {
    let harness = harness(Some("test/alpha"), true).await;
    let app = router(harness.state);

    let (_, body) = call(&app, "/api/model").await;
    let models = body.unwrap()["data"].as_array().unwrap().clone();
    assert!(
        models.iter().all(|model| model["providerID"] != "off"),
        "{models:?}"
    );
    assert!(
        models.iter().all(|model| model["id"] != "omega"),
        "{models:?}"
    );
}

#[tokio::test]
async fn model_response_has_json_content_type() {
    // Guard the content type of the envelope; the generated client parses JSON.
    let harness = harness(Some("test/alpha"), true).await;
    let app = router(harness.state);
    let response = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/model")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        response.headers().get(CONTENT_TYPE).unwrap(),
        "application/json"
    );
}
