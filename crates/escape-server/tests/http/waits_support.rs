//! Shared fixtures for the `GET /api/session/{sid}/waits` / real detach HTTP
//! scenarios: temp store/config/runtime, a scripted model, a gated job runner
//! and durable `<job-completed>` inbox notices.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::body::{Body, to_bytes};
use axum::http::{Method, Request, StatusCode, header::CONTENT_TYPE};
use escape_config::{ConfigService, LoadOptions};
use escape_jobs::{
    Clock, Job, JobConfig, JobEvents, JobRunner, JobService, RunnerResult, SystemClock,
};
use escape_llm::{Catalog, LlmClient, LlmError, LlmEvent, LlmRequest, LlmStream, SharedLlmClient};
use escape_runtime::{EventSink, ModelClient, Runtime, RuntimeConfig};
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::{Delivery, MessageQuery, NewInbox, NewSession, NewSessionTree, Order, Store};
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tower::ServiceExt;

const CATALOG: &str = r#"{
  "test": {
    "id": "test",
    "name": "Test Provider",
    "env": ["TEST_API_KEY"],
    "models": {
      "alpha": {
        "id": "alpha",
        "type": "chat",
        "name": "Alpha",
        "release_date": "2025-01-02",
        "modalities": {"input": ["text"], "output": ["text"]},
        "capabilities": {"tools": {"supported": true}, "temperature": true},
        "limit": {"context": 100000, "output": 10000},
        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
        "api": {
          "chat-completions": {
            "base_url": "http://unused.invalid",
            "sdk": {"aisdk": "@ai-sdk/openai-compatible"}
          }
        }
      }
    }
  }
}"#;

pub(crate) use crate::waits_events::{text_events, tool_events};

pub(crate) struct ScriptedModel {
    scripts: Mutex<VecDeque<Vec<LlmEvent>>>,
    calls: AtomicUsize,
}

impl ScriptedModel {
    fn new(scripts: Vec<Vec<LlmEvent>>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            calls: AtomicUsize::new(0),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

impl ModelClient for ScriptedModel {
    fn stream(&self, _request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let events = self
            .scripts
            .lock()
            .expect("scripts")
            .pop_front()
            .unwrap_or_default();
        Box::pin(async move { Ok(stream::iter(events).boxed()) })
    }
}

pub(crate) struct GateRunner {
    pub(crate) started: AtomicUsize,
    release: tokio::sync::Semaphore,
}

impl GateRunner {
    pub(crate) fn new() -> Arc<Self> {
        Arc::new(Self {
            started: AtomicUsize::new(0),
            release: tokio::sync::Semaphore::new(0),
        })
    }

    pub(crate) fn release(&self) {
        self.release.add_permits(1);
    }
}

impl JobRunner for GateRunner {
    fn run<'a>(&'a self, _job: &'a Job) -> BoxFuture<'a, RunnerResult> {
        self.started.fetch_add(1, Ordering::SeqCst);
        Box::pin(async move {
            let _permit = self.release.acquire().await.expect("test releases job");
            RunnerResult::success()
        })
    }
}

struct NotifyJobEvents {
    store: Arc<Store>,
}

impl JobEvents for NotifyJobEvents {
    fn changed(&self, job: &Job) {
        if !job.notify_on_finish
            || !matches!(
                job.state,
                escape_jobs::JobState::Succeeded { .. }
                    | escape_jobs::JobState::Failed { .. }
                    | escape_jobs::JobState::Cancelled
            )
        {
            return;
        }
        let Some(session) = job.notify_session_id.clone() else {
            return;
        };
        let body = format!(
            "<job-completed id=\"{}\" status=\"{}\"></job-completed>",
            job.id,
            job.state.label()
        );
        let store = Arc::clone(&self.store);
        let job_id = job.id.clone();
        tokio::spawn(async move {
            let _ = store
                .enqueue(NewInbox {
                    id: format!("msg_job_{job_id}_{session}"),
                    session_id: session,
                    kind: "user".to_owned(),
                    payload: json!({"text": body, "time": {"created": escape_types::now_millis()}}),
                    delivery: Delivery::Queue,
                })
                .await;
        });
    }
}

pub(crate) struct WaitHarness {
    _root: TempDir,
    pub(crate) work: PathBuf,
    pub(crate) store: Arc<Store>,
    _runtime: Arc<Runtime>,
    pub(crate) jobs: Arc<JobService>,
    pub(crate) runner: Arc<GateRunner>,
    pub(crate) model: Arc<ScriptedModel>,
    pub(crate) app: axum::Router,
    pub(crate) session: String,
    _sink: Arc<BusSink>,
    _clock: Arc<dyn Clock>,
}

impl WaitHarness {
    pub(crate) async fn new(scripts: Vec<Vec<LlmEvent>>) -> Self {
        assert_offline();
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
        let session = "ses_waits_root".to_owned();
        create_session(&store, &session, None, &work, "primary", &session, 0).await;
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
        let runner = GateRunner::new();
        let clock: Arc<dyn Clock> = Arc::new(SystemClock);
        let jobs = Arc::new(JobService::new(
            JobConfig::default(),
            runner.clone() as Arc<dyn JobRunner>,
            Arc::new(NotifyJobEvents {
                store: Arc::clone(&store),
            }),
            Arc::new(SystemClock),
        ));
        let model = ScriptedModel::new(scripts);
        let runtime = Runtime::new_with_model_client(
            RuntimeConfig {
                store: Arc::clone(&store),
                config: Arc::clone(&config),
                catalog: Arc::new(escape_llm::CatalogCell::from_arc(Arc::clone(&catalog))),
                client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                tools: Arc::new(ToolRegistry::with_defaults()),
                sink: Arc::clone(&sink) as Arc<dyn EventSink>,
                permissions: broker.clone(),
            },
            Arc::clone(&model) as Arc<dyn ModelClient>,
        )
        .with_jobs(Arc::clone(&jobs));
        runtime.start().await.expect("runtime starts");
        let runtime = Arc::new(runtime);
        let state = base_state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker)
            .with_jobs(Arc::clone(&jobs));
        let app = router(state);
        Self {
            _root: root,
            work,
            store,
            _runtime: runtime,
            jobs,
            runner,
            model,
            app,
            session,
            _sink: sink,
            _clock: clock,
        }
    }

    pub(crate) async fn create_child(&self, id: &str) -> String {
        create_session(
            &self.store,
            id,
            Some(&self.session),
            &self.work,
            "subagent",
            &self.session,
            1,
        )
        .await;
        id.to_owned()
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
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let waits = self.waits(session).await;
            if waits.len() >= count {
                return waits;
            }
            assert!(Instant::now() < deadline, "waits never reached {count}");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }

    pub(crate) async fn wait_for_running_tool_parts(&self, count: usize) -> Vec<Value> {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let parts: Vec<Value> = self
                .messages(&self.session)
                .await
                .iter()
                .filter_map(|message| message.get("content").and_then(Value::as_array).cloned())
                .flatten()
                .filter(|part| {
                    part.get("type").and_then(Value::as_str) == Some("tool")
                        && part.pointer("/state/status").and_then(Value::as_str) == Some("running")
                        && part
                            .pointer("/state/metadata/waitID")
                            .and_then(Value::as_str)
                            .is_some()
                })
                .collect();
            if parts.len() >= count {
                return parts;
            }
            assert!(
                Instant::now() < deadline,
                "running tool parts never reached {count}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn assert_offline() {
    assert!(
        std::env::var_os("ESCAPE_WEB_DIST").is_none(),
        "run server tests with env -u ESCAPE_WEB_DIST"
    );
}

async fn create_session(
    store: &Store,
    id: &str,
    parent_id: Option<&str>,
    work: &std::path::Path,
    role: &str,
    root_id: &str,
    depth: u32,
) {
    store
        .create_session_with_tree(
            NewSession {
                id: id.to_owned(),
                parent_id: parent_id.map(str::to_owned),
                project_id: "prj_waits".to_owned(),
                directory: work.to_string_lossy().into_owned(),
                title: Some(id.to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: root_id.to_owned(),
                depth,
                role: role.to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("session created");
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

#[allow(dead_code)]
fn _use_clock(_: &dyn Clock) {}
