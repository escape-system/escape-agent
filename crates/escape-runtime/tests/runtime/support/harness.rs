//! Temp-store runtime harness: config tree, SQLite store, scripted model and
//! the waiters used to settle asynchronous runtime work.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_runtime::{PermissionHandler, Runtime, RuntimeConfig, ScribeModel};
use escape_store::{Delivery, MessageQuery, NewInbox, NewSession, Order, Store};
use escape_tools::ToolRegistry;
use escape_types::MessageId;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::fakes::{Script, ScriptedModel, TestSink};

/// Upper bound for any test waiter that polls for a durable row or a published
/// event.
///
/// These waits are event/row driven, so the value is only a liveness net: a
/// correct run returns as soon as the condition holds. It must stay far above
/// the worst case of a heavily contended GitHub Actions runner (2 cores, many
/// test binaries in parallel) because a suite that fails on a slow runner is a
/// broken suite. Five seconds — the previous value — was not enough there.
pub(crate) const EVENT_WAIT: Duration = Duration::from_secs(60);

/// Poll interval for the waiters above: short enough to stay snappy, long
/// enough not to spin a starved runner.
pub(crate) const POLL: Duration = Duration::from_millis(15);

/// Budget for `wait_idle` in tests.
///
/// A turn now settles *after* the awaited auto-title request, whose own cap is
/// `escape_runtime::turn::title::TITLE_FINISH_WAIT` (10s). A test deadline equal to
/// that cap can expire in the same instant the title request times out, so the
/// idle wait must be strictly larger than every in-turn budget it can absorb.
pub(crate) const IDLE_WAIT: Duration = Duration::from_secs(60);

pub(crate) const CATALOG: &str = r#"{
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
  },
  "other": {
    "id": "other",
    "name": "Other Provider",
    "env": ["OTHER_API_KEY"],
    "models": {
      "gamma": {
        "id": "gamma",
        "type": "chat",
        "name": "Gamma",
        "release_date": "2025-01-04",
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

pub(crate) struct Harness {
    pub(crate) root: TempDir,
    pub(crate) work: PathBuf,
    pub(crate) runtime: Runtime,
    pub(crate) config: RuntimeConfig,
    pub(crate) store: Arc<Store>,
    pub(crate) sink: TestSink,
    pub(crate) model: Arc<ScriptedModel>,
    pub(crate) session: String,
}

impl Harness {
    pub(crate) async fn new(
        scripts: Vec<Script>,
        permissions: Arc<dyn PermissionHandler>,
        config_content: Value,
        session_permissions: Option<Value>,
    ) -> Self {
        Self::new_with_tools(
            scripts,
            permissions,
            config_content,
            session_permissions,
            Arc::new(ToolRegistry::with_defaults()),
        )
        .await
    }

    pub(crate) async fn new_with_setup(
        scripts: Vec<Script>,
        permissions: Arc<dyn PermissionHandler>,
        config_content: Value,
        session_permissions: Option<Value>,
        setup: impl FnOnce(&Path),
    ) -> Self {
        Self::new_with_setup_and_tools(
            scripts,
            permissions,
            config_content,
            session_permissions,
            setup,
            Arc::new(ToolRegistry::with_defaults()),
        )
        .await
    }

    pub(crate) async fn new_with_tools(
        scripts: Vec<Script>,
        permissions: Arc<dyn PermissionHandler>,
        config_content: Value,
        session_permissions: Option<Value>,
        tools: Arc<ToolRegistry>,
    ) -> Self {
        Self::new_with_setup_and_tools(
            scripts,
            permissions,
            config_content,
            session_permissions,
            |_| {},
            tools,
        )
        .await
    }

    async fn new_with_setup_and_tools(
        scripts: Vec<Script>,
        permissions: Arc<dyn PermissionHandler>,
        config_content: Value,
        session_permissions: Option<Value>,
        setup: impl FnOnce(&Path),
        tools: Arc<ToolRegistry>,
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
                .expect("store opens"),
        );
        let session = "ses_runtime_test".to_owned();
        store
            .create_session(NewSession {
                id: session.clone(),
                parent_id: None,
                project_id: "prj_runtime_test".to_owned(),
                directory: path(&work),
                title: Some("runtime test".to_owned()),
                agent: Some("engineer".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: session_permissions,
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
            tools,
            sink: Arc::new(sink.clone()),
            permissions,
        };
        let runtime = Runtime::new_with_model_client(config.clone(), Arc::clone(&model) as _);
        Self {
            root,
            work,
            runtime,
            config,
            store,
            sink,
            model,
            session,
        }
    }

    pub(crate) async fn enqueue(&self, text: &str) -> String {
        self.enqueue_with(text, Delivery::Steer).await
    }

    pub(crate) async fn enqueue_with(&self, text: &str, delivery: Delivery) -> String {
        let id = MessageId::new().into_inner();
        self.store
            .enqueue(NewInbox {
                id: id.clone(),
                session_id: self.session.clone(),
                kind: "user".to_owned(),
                payload: json!({"text": text, "time": {"created": escape_types::now_millis()}}),
                delivery,
            })
            .await
            .expect("enqueued");
        id
    }

    /// How many `session.inbox.delivered` events this session published for
    /// `inbox_id`.
    pub(crate) fn delivery_count(&self, inbox_id: &str) -> usize {
        self.sink
            .data("session.inbox.delivered")
            .iter()
            .filter(|data| {
                data["sessionID"].as_str() == Some(self.session.as_str())
                    && data["inboxID"].as_str() == Some(inbox_id)
            })
            .count()
    }

    pub(crate) async fn prompt(&self, text: &str) {
        self.enqueue(text).await;
        self.runtime.notify(&self.session).await.expect("notify");
        self.runtime
            .wait_idle(&self.session, IDLE_WAIT)
            .await
            .expect("idle");
    }

    pub(crate) fn restart(&self) -> Runtime {
        Runtime::new_with_model_client(self.config.clone(), Arc::clone(&self.model) as _)
    }

    pub(crate) fn attach_scribe(mut self, scribe: Arc<dyn ScribeModel>) -> Self {
        self.runtime = self.runtime.clone().with_scribe(scribe);
        self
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

    pub(crate) async fn wait_for_event(&self, kind: &str) {
        let deadline = Instant::now() + EVENT_WAIT;
        while !self.sink.has(kind) {
            assert!(
                Instant::now() < deadline,
                "timed out after {EVENT_WAIT:?} waiting for {kind}; \
                 saw kinds {:#?}",
                self.sink.kinds()
            );
            tokio::time::sleep(POLL).await;
        }
    }

    /// Waits until `count` events of `kind` were published.
    ///
    /// Events are published only after their durable row commits, so a test
    /// that observes a committed row may still be ahead of the event that
    /// describes it.
    pub(crate) async fn wait_for_events(&self, kind: &str, count: usize) {
        let deadline = Instant::now() + EVENT_WAIT;
        while self.sink.count(kind) < count {
            assert!(
                Instant::now() < deadline,
                "timed out after {EVENT_WAIT:?} waiting for {count} {kind} events, \
                 saw {} of {kind} (all kinds {:#?})",
                self.sink.count(kind),
                self.sink.kinds()
            );
            tokio::time::sleep(POLL).await;
        }
    }
}

pub(crate) fn path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}
