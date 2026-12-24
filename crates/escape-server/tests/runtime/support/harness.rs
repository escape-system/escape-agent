use std::path::PathBuf;
use std::sync::Arc;

use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, LlmClient, SharedLlmClient};
use escape_observer::{ObserverConfig, ObserverEngine, ObserverModel, SystemClock};
use escape_runtime::{
    ModelClient, ObserverBinding, RepairChannel, Runtime, RuntimeConfig, StoreGoalStore,
};
use escape_server::observer_host::BusObserverNotifier;
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::{NewSession, Store};
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::{Value, json};
use tempfile::TempDir;

use super::{Script, ScriptedModel, ScriptedObserverModel, path};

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

/// Session id every harness creates. Exposed so a test can script an observer
/// verdict that targets it before the harness exists.
pub(crate) const SESSION: &str = "ses_server_runtime";

pub(crate) struct Harness {
    _root: TempDir,
    work: PathBuf,
    pub(crate) session: String,
    pub(crate) app: axum::Router,
    pub(crate) bus: tokio::sync::broadcast::Sender<Arc<escape_types::EventEnvelope>>,
    pub(crate) runtime: Option<Arc<Runtime>>,
    pub(crate) model: Arc<ScriptedModel>,
    /// Present only for [`Harness::new_with_observer`].
    pub(crate) observer_model: Option<Arc<ScriptedObserverModel>>,
    pub(crate) store: Arc<Store>,
    config: Arc<ConfigService>,
    catalog: Arc<Catalog>,
}

impl Harness {
    pub(crate) async fn new(scripts: Vec<Script>, session_permissions: Option<Value>) -> Self {
        Self::build(scripts, session_permissions, None).await
    }

    /// Like [`Harness::new`], but additionally attaches a real
    /// [`ObserverEngine`] to the runtime and the state, the way
    /// `escape_cli::bootstrap::attach_runtime` does in production.
    ///
    /// The judge is a local double returning `verdicts` in order and counting
    /// calls; the executor is the runtime's real [`RepairChannel`], so any
    /// verdict that reaches the engine is applied for real. `tick_ms` is set
    /// far above the test duration and `min_interval_ms`/`max_calls_per_min`
    /// are disabled, so the only thing that can stop a model call is the
    /// engine's user-stop guard.
    pub(crate) async fn new_with_observer(
        scripts: Vec<Script>,
        session_permissions: Option<Value>,
        verdicts: Vec<String>,
    ) -> Self {
        Self::build(scripts, session_permissions, Some(verdicts)).await
    }

    // One linear harness setup: temp tree, config, catalog, store, observer.
    #[allow(clippy::too_many_lines)]
    async fn build(
        scripts: Vec<Script>,
        session_permissions: Option<Value>,
        observer_verdicts: Option<Vec<String>>,
    ) -> Self {
        let root = tempfile::tempdir().expect("temp dir");
        let work = root.path().join("work");
        std::fs::create_dir_all(&work).expect("work dir");
        std::fs::write(work.join("hello.txt"), "hello world\n").expect("file");
        let command = work.join(".escape-agent/command");
        std::fs::create_dir_all(&command).expect("command dir");
        std::fs::write(
            command.join("deploy.md"),
            "---\ndescription: deploy things\n---\nDeploy $ARGUMENTS now.\n",
        )
        .expect("command file");

        let config = ConfigService::load(
            LoadOptions::new(&work)
                .with_env("HOME", path(root.path()))
                .with_env("USERPROFILE", path(root.path()))
                .with_env("XDG_CONFIG_HOME", path(&root.path().join("config")))
                .with_env("ProgramData", path(&root.path().join("programdata")))
                .with_env("ESCAPE_CONFIG", path(&root.path().join("missing.json")))
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config loads");

        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store opens"),
        );
        let session = SESSION.to_owned();
        store
            .create_session(NewSession {
                id: session.clone(),
                parent_id: None,
                project_id: "prj_server_runtime".to_owned(),
                directory: path(&work),
                title: Some("server runtime".to_owned()),
                agent: Some("build".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: session_permissions,
                time_created: escape_types::now_millis(),
            })
            .await
            .expect("session created");

        let config = Arc::new(config);
        let catalog = Arc::new(Catalog::from_snapshot(CATALOG).expect("catalog"));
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
        .with_store(Arc::clone(&store))
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog));

        let broker = Arc::new(PermissionBroker::from_state(&state));
        let sink = Arc::new(BusSink::from_state(&state));
        let model = ScriptedModel::new(scripts);
        let mut runtime = Runtime::new_with_model_client(
            RuntimeConfig {
                store: Arc::clone(&store),
                config: Arc::clone(&config),
                catalog: Arc::new(escape_llm::CatalogCell::from_arc(Arc::clone(&catalog))),
                client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                tools: Arc::new(ToolRegistry::with_defaults()),
                sink,
                permissions: broker.clone(),
            },
            Arc::clone(&model) as Arc<dyn ModelClient>,
        );

        let mut observer_model = None;
        let mut observer_engine = None;
        if let Some(verdicts) = observer_verdicts {
            let judge = ScriptedObserverModel::new(verdicts);
            let (executor, repairs) = RepairChannel::new();
            let directory: Arc<str> = Arc::from(state.directory().to_string_lossy().as_ref());
            let engine = Arc::new(ObserverEngine::new(
                ObserverConfig {
                    model: Some("test/alpha".to_owned()),
                    // The ticker must not fire during the test: the forced
                    // `POST /observer/check` below is the single engine run,
                    // which keeps the assertion deterministic.
                    tick_ms: 60_000,
                    // No coalescing/rate limiting, so a broken guard would
                    // certainly call the judge instead of a `Skipped` run.
                    min_interval_ms: 0,
                    max_calls_per_min: 100,
                    ..ObserverConfig::default()
                },
                Arc::new(SystemClock),
                Arc::clone(&judge) as Arc<dyn ObserverModel>,
                executor,
                Arc::new(BusObserverNotifier::new(
                    state.bus().clone(),
                    Arc::clone(&store),
                    directory,
                )),
            ));
            runtime = runtime.with_observer(ObserverBinding {
                engine: Arc::clone(&engine),
                goals: Arc::new(StoreGoalStore::new(Arc::clone(&store))),
                repairs,
            });
            observer_model = Some(judge);
            observer_engine = Some(engine);
        }
        runtime.start().await.expect("runtime starts");
        let runtime = Arc::new(runtime);

        let mut state = state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker);
        if let Some(engine) = observer_engine {
            state = state.with_observer_engine(engine);
        }
        let bus = state.bus().clone();
        let app = router(state);
        Self {
            _root: root,
            work,
            session,
            app,
            bus,
            runtime: Some(runtime),
            model,
            observer_model,
            store,
            config,
            catalog,
        }
    }

    pub(crate) async fn without_runtime() -> (Self, axum::Router) {
        let mut harness = Self::new(Vec::new(), None).await;
        let runtime = harness.runtime.take().expect("runtime");
        runtime.shutdown().await;
        let app = router(
            AppState::new(
                ServerInfo {
                    version: "0.0.0-test".to_owned(),
                    pid: 4242,
                    hostname: None,
                    urls: vec![],
                    paths: ServerPaths {
                        tmp: std::env::temp_dir().to_string_lossy().into_owned(),
                    },
                    capabilities: None,
                },
                None,
                harness.work.clone(),
            )
            .with_store(Arc::clone(&harness.store))
            .with_config(Arc::clone(&harness.config))
            .with_catalog(Arc::clone(&harness.catalog)),
        );
        (harness, app)
    }
}
