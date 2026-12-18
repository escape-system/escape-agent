use crate::constants::{ANTIGRAVITY_METHOD_ID, AntigravityEndpoints};
use crate::service::AntigravityService;
use axum::Router as AxumRouter;
use serde_json::{Value, json};
use tokio::net::TcpListener;

pub(super) async fn serve(app: AxumRouter) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let port = listener.local_addr().expect("addr").port();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://127.0.0.1:{port}")
}

pub(super) fn oauth_credential(email: &str) -> Value {
    json!({
        "type": "oauth",
        "methodID": ANTIGRAVITY_METHOD_ID,
        "refresh": "1//stored-token|proj-1",
        "access": "ya29.stale",
        "expires": 1,
        "metadata": {
            "email": email,
            "projectId": "proj-1",
            "managedProjectId": "managed-9"
        }
    })
}

pub(super) async fn open_service_in_dir(dir: &std::path::Path, base: &str) -> AntigravityService {
    let dir_buf = dir.to_path_buf();
    AntigravityService::open(
        None,
        Some(dir_buf.clone()),
        Some(dir_buf),
        AntigravityEndpoints::mock(base),
    )
    .await
    .expect("open service")
}

pub(super) fn resolve_hydrogen(svc: &AntigravityService) -> escape_llm::ResolvedModel {
    let mut catalog = escape_llm::Catalog::from_snapshot("{}").expect("empty");
    svc.overlay_catalog(&mut catalog);
    catalog
        .resolve("google/antigravity-gemini-4-hydrogen#xhigh")
        .expect("resolve hydrogen")
}
