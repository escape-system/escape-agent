//! Shared fixtures for the nested-spawn tests: scripted model, event sink,
//! permission handler, temp-store harness and script builders.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use escape_config::{ConfigService, LoadOptions};
use escape_llm::{
    Catalog, LlmClient, LlmError, LlmEvent, LlmRequest, LlmStream, Role, SharedLlmClient, Usage,
};
use escape_runtime::{
    EventSink, ModelClient, PermissionAsk, PermissionDecision, PermissionHandler, Runtime,
    RuntimeConfig,
};
use escape_store::{Delivery, NewInbox, NewSession, NewSessionTree, Store};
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

/// One scripted provider response. Each call pops the next script.
pub(crate) enum Script {
    Events(Vec<LlmEvent>),
    Delayed {
        events: Vec<LlmEvent>,
        delay: Duration,
    },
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
                Script::Delayed { events, delay } => Ok(stream::iter(events)
                    .then(move |event| async move {
                        tokio::time::sleep(delay).await;
                        event
                    })
                    .boxed()),
            }
        })
    }
}

#[derive(Default)]
struct TestSink {
    events: Mutex<Vec<EventEnvelope>>,
}

impl EventSink for TestSink {
    fn publish(&self, event: EventEnvelope) {
        self.events.lock().expect("events").push(event);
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
    pub(crate) model: Arc<ScriptedModel>,
    pub(crate) session: String,
}

impl Harness {
    pub(crate) async fn new(scripts: Vec<Script>, subagents: Value) -> Self {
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
                .with_env(
                    "ESCAPE_CONFIG_CONTENT",
                    json!({ "subagents": subagents }).to_string(),
                ),
        )
        .expect("config loads");

        let store = Arc::new(
            Store::open(root.path().join("db.sqlite"))
                .await
                .expect("store opens"),
        );
        let session = "ses_nested_root".to_owned();
        store
            .create_session_with_tree(
                NewSession {
                    id: session.clone(),
                    parent_id: None,
                    project_id: "prj_nested_test".to_owned(),
                    directory: path(&work),
                    title: Some("nested root".to_owned()),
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
            .expect("root session");

        let model = ScriptedModel::new(scripts);
        let config = RuntimeConfig {
            store: Arc::clone(&store),
            config: Arc::new(config),
            catalog: Arc::new(escape_llm::CatalogCell::from_arc(Arc::new(
                Catalog::from_snapshot(CATALOG).expect("catalog"),
            ))),
            client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
            tools: Arc::new(ToolRegistry::with_defaults()),
            sink: Arc::new(TestSink::default()),
            permissions: Arc::new(AllowAll),
        };
        let runtime = Runtime::new_with_model_client(config, Arc::clone(&model) as _);
        Self {
            _root: root,
            runtime,
            store,
            model,
            session,
        }
    }

    pub(crate) async fn prompt(&self) {
        self.store
            .enqueue(NewInbox {
                id: MessageId::new().into_inner(),
                session_id: self.session.clone(),
                kind: "user".to_owned(),
                payload: json!({"text": "start", "time": {"created": escape_types::now_millis()}}),
                delivery: Delivery::Steer,
            })
            .await
            .expect("enqueued");
        self.runtime.notify(&self.session).await.expect("notify");
        self.runtime
            .wait_idle(&self.session, Duration::from_secs(15))
            .await
            .expect("idle");
    }
}

fn path(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

fn usage() -> Usage {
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

pub(crate) fn delayed_text_script(text: &str, delay: Duration) -> Script {
    Script::Delayed {
        events: vec![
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
        ],
        delay,
    }
}

pub(crate) fn tool_script(call_id: &str, agent: &str, prompt: &str) -> Script {
    let input = json!({
        "agent": agent,
        "description": prompt.to_lowercase(),
        "prompt": prompt,
        "background": false,
    });
    tool_input_script(call_id, input)
}

fn tool_input_script(call_id: &str, input: Value) -> Script {
    let text = input.to_string();
    Script::Events(vec![
        LlmEvent::StepStart,
        LlmEvent::TextStart,
        LlmEvent::TextDelta {
            delta: "spawning".to_owned(),
        },
        LlmEvent::TextEnd {
            text: "spawning".to_owned(),
        },
        LlmEvent::ToolInputStart {
            id: call_id.to_owned(),
            name: "subagent".to_owned(),
        },
        LlmEvent::ToolInputDelta {
            id: call_id.to_owned(),
            delta: text.clone(),
        },
        LlmEvent::ToolInputEnd {
            id: call_id.to_owned(),
            text,
        },
        LlmEvent::ToolCall {
            id: call_id.to_owned(),
            name: "subagent".to_owned(),
            input,
        },
        LlmEvent::Finish {
            reason: "tool_calls".to_owned(),
            usage: usage(),
        },
    ])
}

pub(crate) fn request_tool_result(request: &LlmRequest, index: usize) -> String {
    request
        .messages
        .iter()
        .filter(|message| message.role == Role::Tool)
        .filter_map(|message| message.content.first())
        .filter_map(|part| match part {
            escape_llm::ContentPart::ToolResult { content, .. } => Some(content.clone()),
            _ => None,
        })
        .nth(index)
        .unwrap_or_default()
}

pub(crate) fn tool_names(request: &LlmRequest) -> Vec<String> {
    request.tools.iter().map(|tool| tool.name.clone()).collect()
}

pub(crate) fn nested_config(max_depth: u32) -> Value {
    json!({
        "enabled": true,
        "max_depth": max_depth,
        "max_children_per_session": 8,
        "allow_spawn": true,
        "default_agent": "general",
        "background_default": false,
    })
}

/// Creates the depth-1 `general` child without notifying it.
///
/// `create_child` lives in `tests/runtime/support.rs`, which is compiled only
/// into the `runtime` binary and brings its own `Harness`/`Script` types; this
/// file owns its own, so the same two store calls are repeated here.
pub(crate) async fn background_child(harness: &Harness) -> String {
    let root = harness
        .store
        .get_session(&harness.session)
        .await
        .expect("root session")
        .expect("root exists");
    let directory = root["location"]["directory"]
        .as_str()
        .expect("root directory")
        .to_owned();
    let project_id = root["projectID"].as_str().expect("root project").to_owned();
    let child = "ses_child".to_owned();
    harness
        .store
        .create_session_with_tree(
            NewSession {
                id: child.clone(),
                parent_id: Some(harness.session.clone()),
                project_id,
                directory,
                title: Some("background child".to_owned()),
                agent: Some("general".to_owned()),
                model: Some(json!({"providerID": "test", "id": "alpha"})),
                metadata: None,
                permissions: None,
                time_created: escape_types::now_millis(),
            },
            NewSessionTree {
                root_id: harness.session.clone(),
                depth: 1,
                role: "subagent".to_owned(),
                spawn_allowed: true,
            },
        )
        .await
        .expect("child session");
    child
}
