//! In-process runtime harness for model/ledger/observer fault scenarios:
//! temp store + config, scripted model, recording sink, real repair channel
//! worker (so observer ladder verdicts are applied by the runtime itself).

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_observer::{ObserverConfig, ObserverEngine, RepairExecutor, SystemClock};
use escape_runtime::{
    ModelClient, ObserverBinding, RepairChannel, Runtime, RuntimeConfig, StoreGoalStore,
};
use escape_store::{Delivery, MessageQuery, NewInbox, NewSession, Order, Store};
use escape_tools::ToolRegistry;
use escape_types::MessageId;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::support::*;

pub(crate) const EVENT_WAIT: Duration = Duration::from_secs(60);

pub(crate) struct RuntimeHarness {
    pub(crate) _root: TempDir,
    pub(crate) work: PathBuf,
    pub(crate) store: Arc<Store>,
    pub(crate) config: RuntimeConfig,
    pub(crate) runtime: Runtime,
    pub(crate) sink: TestSink,
    pub(crate) model: Arc<ScriptedModel>,
    pub(crate) session: String,
    pub(crate) repair: Arc<dyn RepairExecutor>,
}

impl RuntimeHarness {
    pub(crate) async fn plain(scripts: Vec<Script>, config_content: Value) -> Self {
        Self::new(scripts, config_content, |_| {}).await
    }

    pub(crate) async fn new(
        scripts: Vec<Script>,
        config_content: Value,
        setup: impl FnOnce(&Path),
    ) -> Self {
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
        let session = "ses_fault_runtime".to_owned();
        store
            .create_session(NewSession {
                id: session.clone(),
                parent_id: None,
                project_id: "prj_fault".to_owned(),
                directory: path(&work),
                title: Some("fault runtime".to_owned()),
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
        let runtime_config = RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::new(config),
            catalog,
            client,
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: Arc::new(sink.clone()),
            permissions: Arc::new(AllowAll),
        };
        let (repair, repairs) = RepairChannel::new();
        let engine = Arc::new(ObserverEngine::new(
            ObserverConfig {
                tick_ms: 60_000,
                min_interval_ms: 0,
                max_calls_per_min: 100,
                ..ObserverConfig::default()
            },
            Arc::new(SystemClock),
            Arc::new(NoopObserverModel),
            Arc::clone(&repair),
            Arc::new(NoopNotifier),
        ));
        let runtime = Runtime::new_with_model_client(
            runtime_config.clone(),
            Arc::clone(&model) as Arc<dyn ModelClient>,
        )
        .with_observer(ObserverBinding {
            engine,
            goals: Arc::new(StoreGoalStore::new(Arc::clone(&store))),
            repairs,
        });
        runtime.start().await.expect("runtime starts");
        Self {
            _root: root,
            work,
            store,
            config: runtime_config,
            runtime,
            sink,
            model,
            session,
            repair,
        }
    }

    pub(crate) fn restart(&self) -> Runtime {
        Runtime::new_with_model_client(
            self.config.clone(),
            Arc::clone(&self.model) as Arc<dyn ModelClient>,
        )
    }

    pub(crate) fn restart_with_jobs(&self, jobs: Arc<escape_jobs::JobService>) -> Runtime {
        self.restart().with_jobs(jobs)
    }

    pub(crate) async fn enqueue(&self, text: &str) -> String {
        let id = MessageId::new().into_inner();
        self.store
            .enqueue(NewInbox {
                id: id.clone(),
                session_id: self.session.clone(),
                kind: "user".to_owned(),
                payload: json!({"text": text, "time": {"created": escape_types::now_millis()}}),
                delivery: Delivery::Steer,
            })
            .await
            .expect("enqueued");
        id
    }

    pub(crate) async fn prompt(&self, text: &str) {
        self.enqueue(text).await;
        self.runtime.notify(&self.session).await.expect("notify");
        self.runtime
            .wait_idle(&self.session, EVENT_WAIT)
            .await
            .expect("idle");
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
}

pub(crate) fn assistants(messages: &[Value]) -> Vec<&Value> {
    messages
        .iter()
        .filter(|message| message.get("type").and_then(Value::as_str) == Some("assistant"))
        .collect()
}

pub(crate) async fn has_assistant_text(harness: &RuntimeHarness, needle: &str) -> bool {
    messages_have_text(&harness.messages().await, needle)
}

pub(crate) fn messages_have_text(messages: &[Value], needle: &str) -> bool {
    messages.iter().any(|message| {
        message.get("type").and_then(Value::as_str) == Some("assistant")
            && message
                .get("content")
                .and_then(Value::as_array)
                .is_some_and(|parts| {
                    parts.iter().any(|part| {
                        part.get("text")
                            .and_then(Value::as_str)
                            .is_some_and(|text| text.contains(needle))
                    })
                })
    })
}

/// `hang_probe` tool: signals `started` and never settles until cancelled.
pub(crate) struct HangProvider {
    pub(crate) started: Arc<tokio::sync::Notify>,
}

struct HangTool {
    started: Arc<tokio::sync::Notify>,
}

#[async_trait::async_trait]
impl escape_tools::Tool for HangTool {
    fn name(&self) -> &'static str {
        "hang_probe"
    }

    fn description(&self) -> &'static str {
        "hang until cancelled"
    }

    fn schema(&self) -> Value {
        json!({"type": "object", "properties": {"expectation": {"type": "object"}}})
    }

    async fn execute(
        &self,
        _ctx: &escape_tools::ToolContext,
        _input: Value,
    ) -> Result<escape_tools::ToolResult, escape_tools::ToolError> {
        self.started.notify_one();
        futures_util::future::pending().await
    }
}

impl escape_runtime::ToolProvider for HangProvider {
    fn tools(
        &self,
        _session: &escape_types::SessionInfo,
        _agent: &str,
    ) -> Vec<Arc<dyn escape_tools::Tool>> {
        vec![Arc::new(HangTool {
            started: Arc::clone(&self.started),
        })]
    }
}
