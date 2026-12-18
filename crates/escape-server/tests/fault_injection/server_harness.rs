//! HTTP router + real runtime + job service harness for the session scenario
//! and timeout/detach race: temp dirs/SQLite, scripted model, held jobs and
//! durable `<job-completed>` inbox notices.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header::CONTENT_TYPE};
use escape_config::{ConfigService, LoadOptions};
use escape_jobs::{Clock, JobConfig, JobRunner, JobService, SystemClock};
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_observer::{ObserverConfig, ObserverEngine, RepairExecutor};
use escape_runtime::{
    EventSink, ModelClient, ObserverBinding, RepairChannel, Runtime, RuntimeConfig, StoreGoalStore,
};
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::{MessageQuery, NewSession, NewSessionTree, Order, Store};
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

use crate::server_jobs::{HoldRunner, NotifyJobEvents};
use crate::support::*;

pub(crate) const SESSION: &str = "ses_fault_http";

pub(crate) struct ServerHarness {
    _root: TempDir,
    pub(crate) work: PathBuf,
    pub(crate) store: Arc<Store>,
    pub(crate) jobs: Arc<JobService>,
    pub(crate) runner: Arc<HoldRunner>,
    pub(crate) model: Arc<ScriptedModel>,
    pub(crate) runtime: Arc<Runtime>,
    pub(crate) app: axum::Router,
    pub(crate) session: String,
    pub(crate) repair: Arc<dyn RepairExecutor>,
}

impl ServerHarness {
    pub(crate) async fn new(
        scripts: Vec<Script>,
        config_content: Value,
        setup: impl FnOnce(&Path),
    ) -> Self {
        assert!(
            std::env::var_os("ESCAPE_WEB_DIST").is_none(),
            "run server tests with env -u ESCAPE_WEB_DIST"
        );
        let root = tempfile::tempdir().expect("temp dir");
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        std::fs::write(work.join("hello.txt"), "hello world\n").expect("file");
        setup(&work);
        let config = ConfigService::load(
            LoadOptions::new(&work)
                .with_env("HOME", path(root.path()))
                .with_env("USERPROFILE", path(root.path()))
                .with_env("XDG_CONFIG_HOME", path(&root.path().join("config")))
                .with_env("ProgramData", path(&root.path().join("programdata")))
                .with_env("ESCAPE_CONFIG", path(&root.path().join("missing.json")))
                .with_env("ESCAPE_CONFIG_CONTENT", config_content.to_string()),
        )
        .expect("config loads");
        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store"),
        );
        let session = SESSION.to_owned();
        store
            .create_session_with_tree(
                NewSession {
                    id: session.clone(),
                    parent_id: None,
                    project_id: "prj_fault_http".to_owned(),
                    directory: path(&work),
                    title: Some("fault http".to_owned()),
                    agent: Some("engineer".to_owned()),
                    model: Some(json!({"providerID": "test", "id": "alpha"})),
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
        let config = Arc::new(config);
        let catalog = Arc::new(Catalog::from_snapshot(CATALOG).expect("catalog"));
        let base_state = AppState::new(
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
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog));
        let sink = Arc::new(BusSink::from_state(&base_state));
        let broker = Arc::new(PermissionBroker::from_state(&base_state));
        let runner = HoldRunner::new("detach-build");
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let jobs = Arc::new(JobService::new(
            JobConfig::default(),
            Arc::clone(&runner) as Arc<dyn JobRunner>,
            Arc::new(NotifyJobEvents {
                store: Arc::clone(&store),
            }),
            clock,
        ));
        let model = ScriptedModel::new(scripts);
        let runtime_config = RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::clone(&config),
            catalog: Arc::new(escape_llm::CatalogCell::from_arc(Arc::clone(&catalog))),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: Arc::clone(&sink) as Arc<dyn EventSink>,
            permissions: broker.clone(),
        };
        let (repair, repairs) = RepairChannel::new();
        let engine = Arc::new(ObserverEngine::new(
            ObserverConfig {
                tick_ms: 60_000,
                min_interval_ms: 0,
                max_calls_per_min: 100,
                ..ObserverConfig::default()
            },
            Arc::new(escape_observer::SystemClock),
            Arc::new(NoopObserverModel),
            Arc::clone(&repair),
            Arc::new(NoopNotifier),
        ));
        let runtime = Runtime::new_with_model_client(
            runtime_config,
            Arc::clone(&model) as Arc<dyn ModelClient>,
        )
        .with_jobs(Arc::clone(&jobs))
        .with_observer(ObserverBinding {
            engine,
            goals: Arc::new(StoreGoalStore::new(Arc::clone(&store))),
            repairs,
        });
        runtime.start().await.expect("runtime starts");
        let runtime = Arc::new(runtime);
        let jobs = Arc::clone(&jobs);
        let state = base_state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker)
            .with_jobs(Arc::clone(&jobs));
        let app = router(state);
        Self {
            _root: root,
            work,
            store,
            jobs,
            runner,
            model,
            runtime,
            app,
            session,
            repair,
        }
    }

    pub(crate) async fn prompt(&self, session: &str, text: &str) -> StatusCode {
        let (status, body) = call(
            &self.app,
            Method::POST,
            &format!("/api/session/{session}/prompt"),
            Some(json!({"text": text})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        status
    }

    pub(crate) async fn waits(&self, session: &str) -> Vec<Value> {
        let (status, body) = call(
            &self.app,
            Method::GET,
            &format!("/api/session/{session}/waits"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body:?}");
        body.expect("waits body")["waits"]
            .as_array()
            .expect("waits array")
            .clone()
    }

    pub(crate) async fn background(&self, session: &str) -> StatusCode {
        let (status, _) = call(
            &self.app,
            Method::POST,
            &format!("/api/session/{session}/background"),
            None,
        )
        .await;
        status
    }

    pub(crate) async fn messages(&self, session: &str) -> Vec<Value> {
        let mut cursor = None;
        let mut out = Vec::new();
        loop {
            let page = self
                .store
                .list_messages(MessageQuery {
                    session_id: session.to_owned(),
                    limit: 200,
                    order: Order::Asc,
                    cursor,
                    kind: None,
                })
                .await
                .expect("messages");
            out.extend(page.items);
            match page.cursor.next {
                Some(next) => cursor = Some(next),
                None => return out,
            }
        }
    }

    pub(crate) async fn wait_for_waits(&self, session: &str, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let waits = self.waits(session).await;
            if waits.len() >= count {
                return waits;
            }
            assert!(Instant::now() < deadline, "waits never reached {count}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(crate) async fn wait_for_running_tool_part(&self, session: &str) -> Value {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let found = self
                .messages(session)
                .await
                .into_iter()
                .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
                .flatten()
                .find(|part| {
                    part.get("type").and_then(Value::as_str) == Some("tool")
                        && part.pointer("/state/status").and_then(Value::as_str) == Some("running")
                        && part
                            .pointer("/state/metadata/waitID")
                            .and_then(Value::as_str)
                            .is_some()
                });
            if let Some(part) = found {
                return part;
            }
            assert!(
                Instant::now() < deadline,
                "running tool part never appeared"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(crate) async fn wait_for_assistant_text(&self, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let messages = self.messages(&self.session).await;
            let found = messages.iter().any(|message| {
                message.get("type").and_then(Value::as_str) == Some("assistant")
                    && message.to_string().contains(needle)
            });
            if found {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "assistant text {needle:?} missing"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(crate) async fn wait_for_job_notification(&self, job_id: &str) {
        let deadline = Instant::now() + Duration::from_secs(20);
        let needle = format!("<job-completed id=\"{job_id}\"");
        loop {
            let inbox = self.store.list_inbox(&self.session).await.expect("inbox");
            let inbox_hit = inbox.iter().any(|item| value_contains_text(item, &needle));
            let message_hit = self
                .messages(&self.session)
                .await
                .iter()
                .any(|message| value_contains_text(message, &needle));
            if inbox_hit || message_hit {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "job completion notification for {job_id} missing"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }
    }
}

fn value_contains_text(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(text) => text.contains(needle),
        Value::Array(items) => items.iter().any(|item| value_contains_text(item, needle)),
        Value::Object(map) => map.values().any(|item| value_contains_text(item, needle)),
        _ => false,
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
    let bytes = to_bytes(response.into_body(), 1 << 24).await.unwrap();
    let value = if bytes.is_empty() {
        None
    } else {
        Some(serde_json::from_slice(&bytes).expect("json body"))
    };
    (status, value)
}
