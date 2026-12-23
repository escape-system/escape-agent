use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_server::{AppState, router};
use escape_store::{NewSession, Store};
use escape_types::{ServerInfo, ServerPaths, now_millis};
use serde_json::{Value, json};
use tower::ServiceExt;

pub(crate) struct Harness {
    _db: tempfile::TempDir,
    pub(crate) app: axum::Router,
    pub(crate) state: AppState,
    pub(crate) store: Arc<Store>,
    pub(crate) root: String,
    pub(crate) child: String,
}

pub(crate) async fn harness() -> Harness {
    let db = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(db.path().join("data.sqlite")).await.unwrap());
    let directory = db.path().to_string_lossy().into_owned();
    let root = "ses_root".to_owned();
    let child = "ses_child".to_owned();
    for (id, parent) in [(root.as_str(), None), (child.as_str(), Some(root.as_str()))] {
        store
            .create_session(NewSession {
                id: id.to_owned(),
                parent_id: parent.map(str::to_owned),
                project_id: "prj_test".to_owned(),
                directory: directory.clone(),
                title: Some(format!("session {id}")),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: now_millis(),
            })
            .await
            .unwrap();
    }

    let state = AppState::new(
        ServerInfo {
            version: "0.0.0-test".to_owned(),
            pid: 4242,
            hostname: Some("127.0.0.1".to_owned()),
            urls: vec!["http://127.0.0.1:4096".to_owned()],
            paths: ServerPaths {
                tmp: std::env::temp_dir().to_string_lossy().into_owned(),
            },
            capabilities: None,
        },
        None,
        db.path().to_path_buf(),
    )
    .with_store(Arc::clone(&store));
    let app = router(state.clone());

    Harness {
        _db: db,
        app,
        state,
        store,
        root,
        child,
    }
}

pub(crate) async fn call(
    app: &axum::Router,
    method: Method,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Option<Value>) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    let response = app
        .clone()
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).unwrap())
    };
    (status, value)
}

pub(crate) fn data(value: Option<Value>) -> Value {
    value.expect("body")["data"].clone()
}

/// Never called by the observer-check route; it only satisfies [`RuntimeConfig`].
pub(crate) struct NoopModel;

impl escape_runtime::ModelClient for NoopModel {
    fn stream(
        &self,
        _request: escape_llm::LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<escape_llm::LlmStream, escape_llm::LlmError>>
    {
        Box::pin(async {
            Ok(futures_util::StreamExt::boxed(
                futures_util::stream::empty::<escape_llm::LlmEvent>(),
            ))
        })
    }
}
