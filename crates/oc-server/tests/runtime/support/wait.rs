use std::time::{Duration, Instant};

use axum::http::Method;
use serde_json::Value;

use super::{Harness, call};

pub(crate) async fn wait_for_permission(harness: &Harness) -> Value {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let pending = harness.pending().await;
        if let Some(request) = pending.first() {
            return request.clone();
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for permission request"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) async fn wait_until_active(harness: &Harness) {
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let (_, body) = call(&harness.app, Method::GET, "/api/session/active", None).await;
        if body
            .as_ref()
            .and_then(|body| body["data"].get(&harness.session))
            .is_some()
        {
            return;
        }
        assert!(Instant::now() < deadline, "session never became active");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
