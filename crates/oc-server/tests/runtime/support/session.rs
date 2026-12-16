use axum::body::Body;
use axum::body::to_bytes;
use axum::http::{Method, Request, StatusCode};
use serde_json::{Value, json};
use tower::ServiceExt;

use super::{Harness, call};

impl Harness {
    pub(crate) async fn prompt(&self, text: &str) -> (StatusCode, Option<Value>) {
        call(
            &self.app,
            Method::POST,
            &format!("/api/session/{}/prompt", self.session),
            Some(json!({ "text": text })),
        )
        .await
    }

    pub(crate) async fn wait(&self) -> (StatusCode, Option<Value>) {
        call(
            &self.app,
            Method::POST,
            &format!("/api/experimental/session/{}/wait?timeout=10", self.session),
            None,
        )
        .await
    }

    pub(crate) async fn messages(&self) -> Vec<Value> {
        let (_, body) = call(
            &self.app,
            Method::GET,
            &format!("/api/session/{}/message?order=asc", self.session),
            None,
        )
        .await;
        body.expect("messages")["data"]
            .as_array()
            .expect("array")
            .clone()
    }

    pub(crate) async fn log(&self) -> Vec<Value> {
        let response = self
            .app
            .clone()
            .oneshot(
                Request::builder()
                    .uri(format!("/api/session/{}/log?after=0", self.session))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
        String::from_utf8_lossy(&bytes)
            .lines()
            .filter_map(|line| line.strip_prefix("data: "))
            .map(|data| serde_json::from_str(data).expect("event json"))
            .collect()
    }

    pub(crate) async fn pending(&self) -> Vec<Value> {
        let (_, body) = call(
            &self.app,
            Method::GET,
            &format!("/api/session/{}/permission", self.session),
            None,
        )
        .await;
        body.expect("permission list")["data"]
            .as_array()
            .expect("array")
            .clone()
    }

    pub(crate) async fn reply(&self, request_id: &str, decision: &str) -> StatusCode {
        let (status, _) = call(
            &self.app,
            Method::POST,
            &format!(
                "/api/session/{}/permission/{request_id}/reply",
                self.session
            ),
            Some(json!({ "decision": decision, "message": "not now" })),
        )
        .await;
        status
    }
}
