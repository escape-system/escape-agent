use axum::http::StatusCode;
use escape_server::router;

use crate::support::{call, harness};

#[tokio::test]
async fn default_model_resolves_the_config_reference() {
    let harness = harness(Some("test/alpha"), true).await;
    let app = router(harness.state);

    let (status, body) = call(&app, "/api/model/default").await;
    assert_eq!(status, StatusCode::OK);
    let body = body.unwrap();
    assert!(body["location"]["directory"].is_string());
    assert_eq!(body["data"]["id"], "alpha");
    assert_eq!(body["data"]["providerID"], "test");
}

#[tokio::test]
async fn default_model_is_404_when_unset_unknown_or_unavailable() {
    let unset = harness(None, true).await;
    let app = router(unset.state);
    let (status, body) = call(&app, "/api/model/default").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ModelNotFoundError");
    assert_eq!(body["providerID"], "");
    assert_eq!(body["modelID"], "");

    let unknown_model = harness(Some("test/nope"), true).await;
    let app = router(unknown_model.state);
    let (status, body) = call(&app, "/api/model/default").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ModelNotFoundError");
    assert_eq!(body["providerID"], "test");
    assert_eq!(body["modelID"], "nope");

    let unknown_provider = harness(Some("nope/alpha"), true).await;
    let app = router(unknown_provider.state);
    let (status, body) = call(&app, "/api/model/default").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(body.unwrap()["providerID"], "nope");

    let disabled = harness(Some("off/omega"), true).await;
    let app = router(disabled.state);
    let (status, body) = call(&app, "/api/model/default").await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    let body = body.unwrap();
    assert_eq!(body["_tag"], "ModelNotFoundError");
    assert_eq!(body["providerID"], "off");
    assert_eq!(body["modelID"], "omega");
    assert!(
        body["message"]
            .as_str()
            .is_some_and(|message| message.contains("not available")),
        "{body:?}"
    );
}
