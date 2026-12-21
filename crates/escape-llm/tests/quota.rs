//! Offline tests for HTTP rate-limit header capture and provider quota probing.

use axum::Router;
use tokio::net::TcpListener;

#[path = "quota/edge_cases.rs"]
mod edge_cases;
#[path = "quota/headers.rs"]
mod headers;
#[path = "quota/opencode_go.rs"]
mod opencode_go;
#[path = "quota/opendesign.rs"]
mod opendesign;
#[path = "quota/probes.rs"]
mod probes;

pub(crate) async fn spawn_mock_server(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{addr}")
}
