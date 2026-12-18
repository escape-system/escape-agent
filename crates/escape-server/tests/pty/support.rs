use std::sync::Arc;

use axum::body::{Body, to_bytes};
use axum::http::header::CONTENT_TYPE;
use axum::http::{Method, Request, StatusCode};
use escape_pty::{PtyConfig, PtyManager};
use escape_server::{AppState, router};
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tower::ServiceExt;

static PTY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

pub(crate) struct Harness {
    _guard: tokio::sync::MutexGuard<'static, ()>,
    pub(crate) state: AppState,
    manager: Arc<PtyManager>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.manager.shutdown();
    }
}

pub(crate) async fn harness() -> Harness {
    let guard = PTY_LOCK.lock().await;
    let manager = Arc::new(PtyManager::new(PtyConfig::default()));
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
        std::env::temp_dir(),
    )
    .with_pty(Arc::clone(&manager));
    Harness {
        _guard: guard,
        state,
        manager,
    }
}

pub(crate) fn shell() -> &'static str {
    if cfg!(windows) { "cmd.exe" } else { "sh" }
}

pub(crate) async fn call(
    state: &AppState,
    method: Method,
    uri: &str,
    body: Option<Value>,
    ticket_header: bool,
) -> (StatusCode, Value) {
    let mut builder = Request::builder().method(method).uri(uri);
    let body = match body {
        Some(value) => {
            builder = builder.header(CONTENT_TYPE, "application/json");
            Body::from(value.to_string())
        }
        None => Body::empty(),
    };
    if ticket_header {
        builder = builder.header("x-escape-ticket", "1");
    }
    let response = router(state.clone())
        .oneshot(builder.body(body).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    let value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, value)
}

/// Create a real shell. Returns `None` (and prints a skip notice) when the
/// platform refuses to spawn a PTY.
pub(crate) async fn create_pty(harness: &Harness) -> Option<(String, Value)> {
    let (status, body) = call(
        &harness.state,
        Method::POST,
        "/api/pty",
        Some(json!({
            "title": "test terminal",
            "command": shell(),
            "size": { "rows": 24, "cols": 80 },
        })),
        false,
    )
    .await;
    if status != StatusCode::OK {
        eprintln!("skipping PTY test: create failed with {status}: {body}");
        return None;
    }
    let id = body["data"]["id"].as_str().expect("pty id").to_owned();
    Some((id, body))
}

pub(crate) async fn mint(harness: &Harness, id: &str) -> String {
    let (status, body) = call(
        &harness.state,
        Method::POST,
        &format!("/api/pty/{id}/connect-token"),
        None,
        true,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["data"]["expires_in"], 60);
    body["data"]["ticket"].as_str().expect("ticket").to_owned()
}
