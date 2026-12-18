use axum::body::Body;
use axum::http::{Request, StatusCode};
use escape_server::router;
use serde_json::json;
use tower::ServiceExt;

use crate::support::{json_body, state};

#[tokio::test]
async fn agent_route_redacts_secret_headers_and_empty_parent_id_lists_all() {
    let dir = tempfile::tempdir().unwrap();
    let cfg_path = dir.path().join("escape.json");
    std::fs::write(
        &cfg_path,
        json!({
            "agents": {
                "custom-secret": {
                    "mode": "subagent",
                    "description": "Custom",
                    "request": {
                        "headers": {
                            "Authorization": "Bearer super-secret-jwt",
                            "X-Api-Key": "sk-test-secret",
                            "X-Custom-Header": "public-value"
                        }
                    }
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config =
        escape_config::ConfigService::load(escape_config::LoadOptions::new(dir.path())).unwrap();
    let store = std::sync::Arc::new(escape_store::Store::open_memory().await.unwrap());
    let now = escape_types::now_millis();
    store
        .create_session(escape_store::NewSession {
            id: "ses_list_all_1".to_owned(),
            parent_id: None,
            project_id: "prj_1".to_owned(),
            directory: dir.path().to_string_lossy().into_owned(),
            title: Some("root".to_owned()),
            agent: Some("engineer".to_owned()),
            model: None,
            metadata: None,
            permissions: None,
            time_created: now,
        })
        .await
        .unwrap();
    let app = router(
        state(None)
            .with_config(std::sync::Arc::new(config))
            .with_store(store),
    );

    let one = app
        .clone()
        .oneshot(
            Request::builder()
                .uri("/api/agent/custom-secret")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(one.status(), StatusCode::OK);
    let body = json_body(one).await;
    let headers = &body["data"]["request"]["headers"];
    assert_eq!(headers["Authorization"], "[REDACTED]");
    assert_eq!(headers["X-Api-Key"], "[REDACTED]");
    assert_eq!(headers["X-Custom-Header"], "public-value");

    let list = app
        .oneshot(
            Request::builder()
                .uri("/api/session?parentID=")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(list.status(), StatusCode::OK);
    let list_body = json_body(list).await;
    assert_eq!(list_body["data"].as_array().unwrap().len(), 1);
}
