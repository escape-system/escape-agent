//! Shared fixtures for the mission HTTP scenarios: an offline router with a
//! store/config but no runtime (503 cases) and a polling helper.

use std::future::Future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_config::{ConfigService, LoadOptions};
use escape_server::AppState;
use escape_store::{NewSession, NewSessionTree, Store};
use escape_types::{ServerInfo, ServerPaths};
use tempfile::TempDir;

pub(crate) struct OfflineMissionHarness {
    pub(crate) _root: TempDir,
    pub(crate) session: String,
    pub(crate) app: axum::Router,
}

/// Builds a router whose state has a store but no attached runtime.
pub(crate) async fn offline_harness() -> OfflineMissionHarness {
    let root = tempfile::tempdir().expect("temp dir");
    let work = root.path().join("work");
    std::fs::create_dir_all(&work).expect("work dir");
    let config = ConfigService::load(
        LoadOptions::new(&work)
            .with_env("HOME", work.to_string_lossy())
            .with_env("USERPROFILE", work.to_string_lossy())
            .with_env(
                "XDG_CONFIG_HOME",
                root.path().join("config").to_string_lossy(),
            )
            .with_env(
                "ProgramData",
                root.path().join("programdata").to_string_lossy(),
            )
            .with_env(
                "ESCAPE_CONFIG",
                root.path().join("missing.json").to_string_lossy(),
            )
            .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
    )
    .expect("config loads");
    let store = Arc::new(
        Store::open(root.path().join("db.sqlite"))
            .await
            .expect("store opens"),
    );
    let session = "ses_mission_offline".to_owned();
    store
        .create_session_with_tree(
            NewSession {
                id: session.clone(),
                parent_id: None,
                project_id: "prj_mission".to_owned(),
                directory: work.to_string_lossy().into_owned(),
                title: Some("offline mission session".to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(serde_json::json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: session.clone(),
                depth: 0,
                role: "primary".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("session created");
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
        work.clone(),
    )
    .without_web_dist()
    .with_store(Arc::clone(&store))
    .with_config(Arc::new(config));
    let app = escape_server::router(state);
    OfflineMissionHarness {
        _root: root,
        session,
        app,
    }
}

pub(crate) async fn wait_for<F, Fut, T>(what: &str, mut check: F) -> T
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Option<T>>,
{
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(value) = check().await {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
