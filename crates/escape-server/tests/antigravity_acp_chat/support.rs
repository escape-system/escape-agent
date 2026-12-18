use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_llm::{LlmError, LlmRequest, LlmStream};
use escape_runtime::ModelClient;
use serde_json::Value;
use tower::ServiceExt;

use crate::scripts::FAKE_CHAT_ACP_PYTHON;

pub(crate) struct RejectHttpModel;

impl ModelClient for RejectHttpModel {
    fn stream(
        &self,
        _request: LlmRequest,
    ) -> futures_util::future::BoxFuture<'static, Result<LlmStream, LlmError>> {
        Box::pin(async {
            panic!("antigravity-acp turn must delegate via HarnessTurnHook, never HTTP ModelClient")
        })
    }
}

pub(crate) fn write_fake_chat_agy(dir: &Path) -> std::path::PathBuf {
    let bin = dir.join("fake-chat-agy");
    std::fs::write(&bin, FAKE_CHAT_ACP_PYTHON).expect("write fake agy");
    let mut perms = std::fs::metadata(&bin).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&bin, perms).expect("chmod");
    bin
}

pub(crate) async fn call(
    app: &Router,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let req = match body {
        Some(json_body) => Request::builder()
            .method(method)
            .uri(path)
            .header(CONTENT_TYPE, "application/json")
            .body(Body::from(serde_json::to_vec(&json_body).expect("json")))
            .expect("req"),
        None => Request::builder()
            .method(method)
            .uri(path)
            .body(Body::empty())
            .expect("req"),
    };
    let resp = app.clone().oneshot(req).await.expect("oneshot");
    let status = resp.status();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024)
        .await
        .expect("bytes");
    let parsed = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap_or(Value::Null)
    };
    (status, parsed)
}
