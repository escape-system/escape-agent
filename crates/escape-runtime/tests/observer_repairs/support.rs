use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, LlmError, LlmEvent, LlmRequest, LlmStream, SharedLlmClient};
use escape_observer::{
    ObserverConfig, ObserverEngine, ObserverError, ObserverModel, ObserverNotice, ObserverNotifier,
    RepairExecutor, RepairOutcome,
};
use escape_runtime::{
    EventSink, PermissionAsk, PermissionDecision, PermissionHandler, RepairCommand, Runtime,
    RuntimeConfig, StoreGoalStore,
};
use escape_store::{
    Delivery, MessageQuery, NewInbox, NewMessage, NewSession, NewSessionTree, Order, Store,
};
use escape_tools::ToolRegistry;
use escape_types::{EventEnvelope, MessageId};
use futures_util::future::BoxFuture;
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender};

pub(crate) const ROOT: &str = "ses_observer_root";
pub(crate) const OTHER: &str = "ses_observer_other";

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
      },
      "beta": {
        "id": "beta",
        "type": "chat",
        "name": "Beta",
        "release_date": "2025-01-03",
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

fn path(value: &Path) -> String {
    value.to_string_lossy().into_owned()
}

struct EmptyModel;

impl escape_runtime::ModelClient for EmptyModel {
    fn stream(&self, _request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        Box::pin(async { Ok(stream::empty::<LlmEvent>().boxed()) })
    }
}

/// Keeps a turn running until it is interrupted, so guards that depend on
/// `is_idle` can be exercised.
pub(crate) struct HangingModel;

impl escape_runtime::ModelClient for HangingModel {
    fn stream(&self, _request: LlmRequest) -> BoxFuture<'static, Result<LlmStream, LlmError>> {
        Box::pin(async { Ok(stream::pending::<LlmEvent>().boxed()) })
    }
}

struct AllowAll;

impl PermissionHandler for AllowAll {
    fn resolve(&self, _request: PermissionAsk) -> BoxFuture<'static, PermissionDecision> {
        Box::pin(async { PermissionDecision::Allow })
    }
}

#[derive(Clone, Default)]
pub(crate) struct TestSink {
    events: Arc<Mutex<Vec<EventEnvelope>>>,
}

impl EventSink for TestSink {
    fn publish(&self, event: EventEnvelope) {
        self.events.lock().expect("events").push(event);
    }
}

impl TestSink {
    pub(crate) fn count(&self, kind: &str) -> usize {
        self.events
            .lock()
            .expect("events")
            .iter()
            .filter(|event| event.kind == kind)
            .count()
    }

    pub(crate) fn kinds(&self) -> Vec<String> {
        self.events
            .lock()
            .expect("events")
            .iter()
            .map(|event| event.kind.clone())
            .collect()
    }

    pub(crate) fn data(&self, kind: &str) -> Vec<Value> {
        self.events
            .lock()
            .expect("events")
            .iter()
            .filter(|event| event.kind == kind)
            .map(|event| event.data.clone())
            .collect()
    }
}

struct NoopObserver;

impl ObserverModel for NoopObserver {
    fn judge<'a>(
        &'a self,
        _input: &'a str,
        _cfg: &'a ObserverConfig,
    ) -> escape_observer::BoxFuture<'a, Result<String, ObserverError>> {
        Box::pin(async { Ok("{\"action\":\"none\"}".to_owned()) })
    }
}

struct NoopNotifier;

impl ObserverNotifier for NoopNotifier {
    fn notify(&self, _event: ObserverNotice) {}
}

/// The engine is not driven in these tests; the channel executor is a dummy.
struct NeverExecutor;

impl RepairExecutor for NeverExecutor {
    fn apply<'a>(
        &'a self,
        _verdict: &'a escape_observer::ObserverVerdict,
    ) -> escape_observer::BoxFuture<'a, Result<RepairOutcome, ObserverError>> {
        Box::pin(async {
            Err(ObserverError::Executor(
                "repairs are injected directly in this test".to_owned(),
            ))
        })
    }
}

pub(crate) struct Harness {
    _root: TempDir,
    pub(crate) work: std::path::PathBuf,
    pub(crate) store: Arc<Store>,
    pub(crate) sink: TestSink,
    pub(crate) engine: Arc<ObserverEngine>,
    pub(crate) config: RuntimeConfig,
    /// Direct command sender for the legacy tests; `None` when the harness owns
    /// the real [`escape_runtime::RepairChannel`] executor instead.
    sender: Option<UnboundedSender<RepairCommand>>,
    /// The runtime's own executor half, used by the receipt tests so `apply`
    /// round-trips through the repair worker.
    executor: Option<Arc<dyn RepairExecutor>>,
    pub(crate) runtime: Runtime,
}

impl Harness {
    pub(crate) async fn new(config_content: Value) -> Self {
        Self::with_model(config_content, Arc::new(EmptyModel)).await
    }

    /// A harness that injects commands directly (no executor half).
    pub(crate) async fn with_model(
        config_content: Value,
        model: Arc<dyn escape_runtime::ModelClient>,
    ) -> Self {
        let (sender, repairs) = tokio::sync::mpsc::unbounded_channel();
        let harness = Self::build(
            config_content,
            model,
            repairs,
            Arc::new(escape_observer::SystemClock),
        )
        .await;
        Self {
            sender: Some(sender),
            executor: None,
            ..harness
        }
    }

    /// A harness with a caller-supplied observer clock (deterministic liveness tests).
    pub(crate) async fn with_clock_model(
        config_content: Value,
        model: Arc<dyn escape_runtime::ModelClient>,
        clock: Arc<dyn escape_observer::Clock>,
    ) -> Self {
        let (sender, repairs) = tokio::sync::mpsc::unbounded_channel();
        let harness = Self::build(config_content, model, repairs, clock).await;
        Self {
            sender: Some(sender),
            executor: None,
            ..harness
        }
    }

    /// A harness whose repair worker is fed by the real `RepairChannel`
    /// executor, so `apply` waits for the runtime's receipt.
    pub(crate) async fn with_receipts(config_content: Value) -> Self {
        Self::with_receipts_model(config_content, Arc::new(EmptyModel)).await
    }

    pub(crate) async fn with_receipts_model(
        config_content: Value,
        model: Arc<dyn escape_runtime::ModelClient>,
    ) -> Self {
        let (executor, repairs) = escape_runtime::RepairChannel::new();
        let harness = Self::build(
            config_content,
            model,
            repairs,
            Arc::new(escape_observer::SystemClock),
        )
        .await;
        Self {
            sender: None,
            executor: Some(executor),
            ..harness
        }
    }

    async fn build(
        config_content: Value,
        model: Arc<dyn escape_runtime::ModelClient>,
        repairs: UnboundedReceiver<RepairCommand>,
        clock: Arc<dyn escape_observer::Clock>,
    ) -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        std::fs::write(work.join("hello.txt"), "hello world\n").expect("file");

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
                .expect("store opens"),
        );
        create_root(&store, &path(&work), ROOT).await;

        let catalog = Arc::new(escape_llm::CatalogCell::from_arc(Arc::new(
            Catalog::from_snapshot(CATALOG).expect("catalog"),
        )));
        let client = Arc::new(SharedLlmClient::new(LlmClient::new().expect("client")));
        let sink = TestSink::default();
        let config = RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::new(config),
            catalog,
            client,
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: Arc::new(sink.clone()),
            permissions: Arc::new(AllowAll),
        };
        let engine = Arc::new(ObserverEngine::new(
            ObserverConfig {
                tick_ms: 10_000,
                ..ObserverConfig::default()
            },
            clock,
            Arc::new(NoopObserver),
            Arc::new(NeverExecutor),
            Arc::new(NoopNotifier),
        ));
        let goals: Arc<dyn escape_observer::GoalStore> =
            Arc::new(StoreGoalStore::new(Arc::clone(&store)));
        let runtime = Runtime::new_with_model_client(config.clone(), model).with_observer(
            escape_runtime::ObserverBinding {
                engine: Arc::clone(&engine),
                goals,
                repairs,
            },
        );
        runtime.start().await.expect("start");
        Self {
            _root: root,
            work: work.clone(),
            store,
            sink,
            engine,
            config,
            sender: None,
            executor: None,
            runtime,
        }
    }

    /// Apply one repair verdict through the runtime executor and return the
    /// receipt it answered with.
    pub(crate) async fn apply(
        &self,
        verdict: &escape_observer::ObserverVerdict,
    ) -> Result<RepairOutcome, ObserverError> {
        self.executor
            .as_ref()
            .expect("this harness owns the real repair channel")
            .apply(verdict)
            .await
    }

    pub(crate) fn send(&self, command: RepairCommand) {
        self.sender
            .as_ref()
            .expect("this harness injects commands")
            .send(command)
            .expect("repair command");
    }
}

pub(crate) async fn create_root(store: &Store, directory: &str, id: &str) {
    store
        .create_session(NewSession {
            id: id.to_owned(),
            parent_id: None,
            project_id: "prj_observer_repair".to_owned(),
            directory: directory.to_owned(),
            title: Some("observer repair test".to_owned()),
            agent: Some("engineer".to_owned()),
            model: Some(json!({"providerID": "test", "id": "alpha"})),
            metadata: None,
            permissions: None,
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("session created");
}

pub(crate) async fn create_child(
    harness: &Harness,
    parent: &str,
    id: &str,
    directory: &str,
) -> String {
    let node = harness
        .store
        .session_node(parent)
        .await
        .expect("parent node")
        .expect("parent exists");
    harness
        .store
        .create_session_with_tree(
            NewSession {
                id: id.to_owned(),
                parent_id: Some(parent.to_owned()),
                project_id: "prj_observer_repair".to_owned(),
                directory: directory.to_owned(),
                title: Some(format!("child {id}")),
                agent: Some("general".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: node.root_id,
                depth: node.depth + 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("child created");
    id.to_owned()
}

pub(crate) async fn append_user(harness: &Harness, session: &str, id: &str, text: &str) {
    harness
        .store
        .append_message(NewMessage {
            id: id.to_owned(),
            session_id: session.to_owned(),
            kind: "user".to_owned(),
            data: json!({"text": text}),
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("user message");
}

pub(crate) async fn enqueue_user(harness: &Harness, session: &str, text: &str) {
    harness
        .store
        .enqueue(NewInbox {
            id: MessageId::new().into_inner(),
            session_id: session.to_owned(),
            kind: "user".to_owned(),
            payload: json!({"text": text, "time": {"created": escape_types::now_millis()}}),
            delivery: Delivery::Steer,
        })
        .await
        .expect("user inbox row");
}

/// Observer-flagged synthetic payload of an inbox row or a promoted message.
fn observer_payload(value: &Value) -> Option<&Value> {
    let payload = value.get("payload").unwrap_or(value);
    let observer = payload
        .get("metadata")
        .and_then(|metadata| metadata.get("observer"))
        .and_then(Value::as_bool);
    (observer == Some(true)).then_some(payload)
}

pub(crate) fn observer_text(value: &Value) -> Option<&str> {
    observer_payload(value)
        .and_then(|payload| payload.get("text"))
        .and_then(Value::as_str)
}

pub(crate) fn observer_target(value: &Value) -> Option<&str> {
    observer_payload(value)
        .and_then(|payload| payload.get("metadata"))
        .and_then(|metadata| metadata.get("target"))
        .and_then(Value::as_str)
}

pub(crate) async fn observer_rows(store: &Store, session: &str) -> Vec<Value> {
    let mut rows = store.list_inbox(session).await.expect("inbox");
    let page = store
        .list_messages(MessageQuery {
            session_id: session.to_owned(),
            limit: 200,
            order: Order::Asc,
            cursor: None,
            kind: Some("synthetic".to_owned()),
        })
        .await
        .expect("messages");
    rows.extend(page.items);
    rows
}

pub(crate) async fn wait_for_observer_text(store: &Store, session: &str, expected: &str) -> Value {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(found) = observer_rows(store, session)
            .await
            .into_iter()
            .find(|row| observer_text(row) == Some(expected))
        {
            return found;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for an observer synthetic row with {expected:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) async fn wait_for_model(store: &Store, session: &str, model: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let row = store
            .get_session(session)
            .await
            .expect("session")
            .expect("session exists");
        if row["model"]["id"].as_str() == Some(model) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {session} to switch to {model}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

pub(crate) async fn wait_until_running(runtime: &Runtime, session: &str) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if runtime.active().iter().any(|id| id == session) {
            return;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for {session} to become active"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}
