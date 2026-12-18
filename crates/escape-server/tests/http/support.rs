use axum::body::to_bytes;
use escape_server::AppState;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::Value;

pub(crate) fn state(password: Option<&str>) -> AppState {
    AppState::new(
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
        password.map(str::to_owned),
        std::env::temp_dir(),
    )
    .without_web_dist()
}

pub(crate) async fn json_body(response: axum::response::Response) -> Value {
    let bytes = to_bytes(response.into_body(), 1 << 20).await.unwrap();
    serde_json::from_slice(&bytes).unwrap()
}
