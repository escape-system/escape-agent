//! Shared fixtures for the manual and observer compaction tests: scripted
//! model, event sink and temp-store harness.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use escape_config::{ConfigService, LoadOptions};
use escape_llm::{
    Catalog, LlmClient, LlmError, LlmEvent, LlmRequest, LlmStream, SharedLlmClient, Usage,
};
use escape_runtime::{
    EventSink, ModelClient, PermissionAsk, PermissionDecision, PermissionHandler, Runtime,
    RuntimeConfig,
};
use escape_store::{Delivery, MessageQuery, NewInbox, NewSession, Order, Store};
use escape_tools::ToolRegistry;
use escape_types::{EventEnvelope, MessageId};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;

/// Liveness net for `wait_idle`: large enough that a contended CI runner can
/// never trip it. A turn settles after its awaited auto-title request, which
/// carries its own 10s cap, so this must stay far above that.
pub(crate) const IDLE_WAIT: Duration = Duration::from_secs(60);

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

#[derive(Clone)]
pub(crate) enum Script {
    Events(Vec<LlmEvent>),
    Delayed {
        events: Vec<LlmEvent>,
        delay: Duration,
    },
    /// Simulated provider failure (HTTP 500); the request never yields a stream.
    Fail,
}

pub(crate) struct ScriptedModel {
    scripts: Mutex<VecDeque<Script>>,
    requests: Mutex<Vec<LlmRequest>>,
    calls: AtomicUsize,
}

impl ScriptedModel {
    fn new(scripts: Vec<Script>) -> Arc<Self> {
        Arc::new(Self {
            scripts: Mutex::new(scripts.into()),
            requests: Mutex::new(Vec::new()),
            calls: AtomicUsize::new(0),
        })
    }

    pub(crate) fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }

    pub(crate) fn requests(&self) -> Vec<LlmRequest> {
        self.requests.lock().expect("requests").clone()
    }
}

impl ModelClient for ScriptedModel {
    fn stream(&self, request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        self.requests.lock().expect("requests").push(request);
        self.calls.fetch_add(1, Ordering::SeqCst);
        let script = self
            .scripts
            .lock()
            .expect("scripts")
            .pop_front()
            .unwrap_or_else(|| Script::Events(Vec::new()));
        Box::pin(async move {
            match script {
                Script::Events(events) => Ok(stream::iter(events).boxed()),
                Script::Delayed { events, delay } => {
                    tokio::time::sleep(delay).await;
                    Ok(stream::iter(events).boxed())
                }
                Script::Fail => Err(LlmError::Http {
                    status: 500,
                    message: "scripted provider failure".to_owned(),
                    retry_after_ms: None,
                }),
            }
        })
    }
}

#[derive(Clone, Default)]
pub(crate) struct TestSink {
    pub(crate) events: Arc<Mutex<Vec<EventEnvelope>>>,
}

impl EventSink for TestSink {
    fn publish(&self, event: EventEnvelope) {
        self.events.lock().expect("events").push(event);
    }
}

impl TestSink {
    pub(crate) fn kinds(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("events")
            .iter()
            .map(|event| event.kind.clone())
            .collect()
    }

    /// Bounded wait for the first published event matching `predicate`.
    /// Events are append-only, so the returned envelope stays visible to later
    /// assertions.
    pub(crate) async fn wait_for_event(
        &self,
        timeout: Duration,
        description: &str,
        predicate: impl Fn(&EventEnvelope) -> bool,
    ) -> EventEnvelope {
        let deadline = Instant::now() + timeout;
        loop {
            {
                let events = self.events.lock().expect("events");
                for event in events.iter() {
                    if predicate(event) {
                        return event.clone();
                    }
                }
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for {description}; saw events {:?}",
                self.kinds()
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

struct AllowAll;

impl PermissionHandler for AllowAll {
    fn resolve(&self, _request: PermissionAsk) -> BoxFuture<'static, PermissionDecision> {
        Box::pin(async { PermissionDecision::Allow })
    }
}

pub(crate) struct Harness {
    _root: TempDir,
    pub(crate) runtime: Runtime,
    pub(crate) store: Arc<Store>,
    pub(crate) sink: TestSink,
    pub(crate) model: Arc<ScriptedModel>,
    pub(crate) session: String,
}

impl Harness {
    pub(crate) async fn new(scripts: Vec<Script>) -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");

        let config = ConfigService::load(
            LoadOptions::new(&work)
                .with_env("HOME", path(root.path()))
                .with_env("USERPROFILE", path(root.path()))
                .with_env("XDG_CONFIG_HOME", path(&root.path().join("config")))
                .with_env("ProgramData", path(&root.path().join("programdata")))
                .with_env("ESCAPE_CONFIG", path(&root.path().join("missing.json")))
                .with_env("ESCAPE_CONFIG_CONTENT", json!({}).to_string()),
        )
        .expect("config loads");

        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store opens"),
        );
        let session = "ses_manual_compact".to_owned();
        store
            .create_session(NewSession {
                id: session.clone(),
                parent_id: None,
                project_id: "prj_manual_compact".to_owned(),
                directory: path(&work),
                title: Some("manual compaction".to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session created");

        let catalog = Arc::new(escape_llm::CatalogCell::from_arc(Arc::new(
            Catalog::from_snapshot(CATALOG).expect("catalog"),
        )));
        let client = Arc::new(SharedLlmClient::new(LlmClient::new().expect("client")));
        let sink = TestSink::default();
        let model = ScriptedModel::new(scripts);
        let config = RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::new(config),
            catalog,
            client,
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: Arc::new(sink.clone()),
            permissions: Arc::new(AllowAll),
        };
        let runtime = Runtime::new_with_model_client(config, Arc::clone(&model) as _);
        Self {
            _root: root,
            runtime,
            store,
            sink,
            model,
            session,
        }
    }

    /// Enqueues a manual compaction with `Delivery::Steer`.
    pub(crate) async fn enqueue_compaction_steered(&self) -> String {
        let id = MessageId::new().into_inner();
        self.store
            .enqueue(NewInbox {
                id: id.clone(),
                session_id: self.session.clone(),
                kind: "compaction".to_owned(),
                payload: json!({
                    "time": {"created": escape_types::now_millis()},
                    "status": "pending",
                    "reason": "manual"
                }),
                delivery: Delivery::Steer,
            })
            .await
            .expect("steered compaction enqueued");
        id
    }

    /// Enqueues the same row the HTTP route writes for `POST .../compact`.
    pub(crate) async fn enqueue_compaction(&self) -> String {
        let id = MessageId::new().into_inner();
        self.store
            .enqueue(NewInbox {
                id: id.clone(),
                session_id: self.session.clone(),
                kind: "compaction".to_owned(),
                payload: json!({
                    "time": {"created": escape_types::now_millis()},
                    "status": "pending",
                    "reason": "manual"
                }),
                delivery: Delivery::Queue,
            })
            .await
            .expect("compaction enqueued");
        id
    }

    pub(crate) async fn inbox(&self) -> Vec<Value> {
        self.store.list_inbox(&self.session).await.expect("inbox")
    }

    pub(crate) async fn messages(&self) -> Vec<Value> {
        let mut cursor = None;
        let mut out = Vec::new();
        loop {
            let page = self
                .store
                .list_messages(MessageQuery {
                    session_id: self.session.clone(),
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

    pub(crate) async fn compaction_rows(&self) -> Vec<Value> {
        self.messages()
            .await
            .into_iter()
            .filter(|message| message.get("type").and_then(Value::as_str) == Some("compaction"))
            .collect()
    }

    /// Bounded wait: the inbox row disappears and a finished compaction row
    /// exists.
    pub(crate) async fn wait_compaction_settled(&self, timeout: Duration) -> Vec<Value> {
        let deadline = Instant::now() + timeout;
        loop {
            let rows = self.compaction_rows().await;
            let inbox = self.inbox().await;
            let finished = rows.iter().any(|row| {
                matches!(
                    row.get("status").and_then(Value::as_str),
                    Some("completed" | "failed")
                )
            });
            if inbox.is_empty() && finished {
                return rows;
            }
            assert!(
                Instant::now() < deadline,
                "timed out; inbox={inbox:?} compaction={rows:?}"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }
}

fn path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(crate) fn usage() -> Usage {
    Usage {
        input_tokens: Some(10),
        output_tokens: Some(5),
        total_tokens: Some(15),
        ..Usage::default()
    }
}

pub(crate) fn text_script(text: &str) -> Script {
    Script::Events(vec![
        LlmEvent::StepStart,
        LlmEvent::TextStart,
        LlmEvent::TextDelta {
            delta: text.to_owned(),
        },
        LlmEvent::TextEnd {
            text: text.to_owned(),
        },
        LlmEvent::Finish {
            reason: "stop".to_owned(),
            usage: usage(),
        },
    ])
}
