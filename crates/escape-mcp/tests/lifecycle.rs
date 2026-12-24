//! Lifecycle regression tests for reconnect/shutdown races, generation ordering,
//! and catalog refresh serialization.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::time::Duration;

use async_trait::async_trait;
use escape_mcp::client::ClientOptions;
use escape_mcp::error::{McpError, McpResult};
use escape_mcp::transport::{Transport, TransportEventHandler, TransportFactory};
use escape_mcp::{McpChange, McpClient, McpStatus};
use serde_json::{Value, json};

fn init_payload() -> Value {
    json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {"tools": {"listChanged": true}},
        "serverInfo": {"name": "mock", "version": "1.0.0"}
    })
}

fn tool_list(names: &[&str]) -> Value {
    let tools: Vec<Value> = names
        .iter()
        .map(|name| {
            json!({
                "name": name,
                "description": name,
                "inputSchema": {"type": "object", "properties": {}}
            })
        })
        .collect();
    json!({"tools": tools})
}

#[derive(Debug)]
struct MockTransport {
    handler: RwLock<Option<Arc<dyn TransportEventHandler>>>,
    shutdown_called: AtomicBool,
    expire_call: AtomicBool,
    block_init_started: Option<Arc<tokio::sync::Notify>>,
    block_init_release: Option<Arc<tokio::sync::Notify>>,
    tools_call_count: AtomicU32,
    tools_responses: Vec<Vec<&'static str>>,
    first_list_started: Option<Arc<tokio::sync::Notify>>,
    first_list_release: Option<Arc<tokio::sync::Notify>>,
}

impl MockTransport {
    fn new(tools_responses: Vec<Vec<&'static str>>) -> Arc<Self> {
        Arc::new(Self {
            handler: RwLock::new(None),
            shutdown_called: AtomicBool::new(false),
            expire_call: AtomicBool::new(false),
            block_init_started: None,
            block_init_release: None,
            tools_call_count: AtomicU32::new(0),
            tools_responses,
            first_list_started: None,
            first_list_release: None,
        })
    }

    fn handler(&self) -> Arc<dyn TransportEventHandler> {
        self.handler
            .read()
            .expect("handler")
            .clone()
            .expect("handler installed")
    }
}

#[async_trait]
impl Transport for MockTransport {
    async fn request(
        &self,
        method: &str,
        _params: Option<Value>,
        _timeout: Duration,
    ) -> McpResult<Value> {
        match method {
            "initialize" => {
                if let Some(started) = &self.block_init_started {
                    started.notify_one();
                }
                if let Some(release) = &self.block_init_release {
                    release.notified().await;
                }
                Ok(init_payload())
            }
            "tools/list" => {
                let idx = self.tools_call_count.fetch_add(1, Ordering::SeqCst);
                if idx == 1 {
                    if let Some(started) = &self.first_list_started {
                        started.notify_one();
                    }
                    if let Some(release) = &self.first_list_release {
                        release.notified().await;
                    }
                }
                let names = self
                    .tools_responses
                    .get(idx as usize)
                    .or_else(|| self.tools_responses.last())
                    .map_or(&[][..], Vec::as_slice);
                Ok(tool_list(names))
            }
            "tools/call" => {
                if self.expire_call.swap(false, Ordering::SeqCst) {
                    Err(McpError::SessionExpired)
                } else {
                    Ok(json!({"content": [{"type": "text", "text": "ok"}]}))
                }
            }
            other => Err(McpError::Protocol(format!("unexpected method {other}"))),
        }
    }

    async fn notify(&self, _method: &str, _params: Option<Value>) -> McpResult<()> {
        Ok(())
    }

    fn set_event_handler(&self, handler: Arc<dyn TransportEventHandler>) {
        *self.handler.write().expect("handler") = Some(handler);
    }

    async fn shutdown(&self) {
        self.shutdown_called.store(true, Ordering::SeqCst);
    }
}

#[derive(Debug)]
struct SingleFactory(Arc<MockTransport>);

#[async_trait]
impl TransportFactory for SingleFactory {
    async fn create(&self) -> McpResult<Arc<dyn Transport>> {
        Ok(self.0.clone())
    }
}

#[tokio::test]
async fn reconnect_during_shutdown_never_resurrects_or_leaks() {
    let gen1 = MockTransport::new(vec![vec!["t1"]]);
    gen1.expire_call.store(true, Ordering::SeqCst);

    let init_started = Arc::new(tokio::sync::Notify::new());
    let init_release = Arc::new(tokio::sync::Notify::new());
    let gen2 = Arc::new(MockTransport {
        handler: RwLock::new(None),
        shutdown_called: AtomicBool::new(false),
        expire_call: AtomicBool::new(false),
        block_init_started: Some(init_started.clone()),
        block_init_release: Some(init_release.clone()),
        tools_call_count: AtomicU32::new(0),
        tools_responses: vec![vec!["t2"]],
        first_list_started: None,
        first_list_release: None,
    });

    let statuses = Arc::new(Mutex::new(Vec::new()));
    let sink = statuses.clone();
    let mut options = ClientOptions::new(".");
    options.status_handler = Some(Arc::new(move |event| {
        sink.lock().expect("statuses").push(event.status);
    }));

    let client = McpClient::connect_transport(
        "race",
        gen1.clone(),
        Some(Arc::new(SingleFactory(gen2.clone()))),
        options,
    )
    .await
    .expect("connect");

    let caller = client.clone();
    let call_task = tokio::spawn(async move { caller.call_tool("t1", json!({})).await });

    tokio::time::timeout(Duration::from_secs(2), init_started.notified())
        .await
        .expect("reconnect handshake started");

    tokio::time::timeout(Duration::from_secs(2), client.shutdown())
        .await
        .expect("shutdown should cancel in-flight reconnect promptly");

    let result = tokio::time::timeout(Duration::from_secs(2), call_task)
        .await
        .expect("call finishes")
        .expect("join");
    assert!(result.is_err(), "call must fail after shutdown: {result:?}");
    assert!(
        gen2.shutdown_called.load(Ordering::SeqCst),
        "newly spawned transport must be shut down"
    );
    assert_eq!(client.status(), McpStatus::Disabled);
    assert_eq!(
        statuses.lock().expect("statuses").last(),
        Some(&McpStatus::Disabled)
    );
}

#[tokio::test]
async fn old_transport_on_close_does_not_wipe_reconnected_client() {
    let gen1 = MockTransport::new(vec![vec!["t1"]]);
    gen1.expire_call.store(true, Ordering::SeqCst);
    let gen2 = MockTransport::new(vec![vec!["t2"]]);

    let client = McpClient::connect_transport(
        "gen",
        gen1.clone(),
        Some(Arc::new(SingleFactory(gen2))),
        ClientOptions::new("."),
    )
    .await
    .expect("connect");
    let old_handler = gen1.handler();

    client
        .call_tool("t1", json!({}))
        .await
        .expect("reconnect and retry succeed");
    assert_eq!(client.status(), McpStatus::Connected);

    old_handler.on_close("stale close".to_owned()).await;
    assert_eq!(client.status(), McpStatus::Connected);
    assert_eq!(
        client
            .tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>(),
        vec!["t1"]
    );
    client.shutdown().await;
}

#[tokio::test]
async fn list_changed_refreshes_before_emit_and_serializes_overlapping() {
    let first_started = Arc::new(tokio::sync::Notify::new());
    let first_release = Arc::new(tokio::sync::Notify::new());
    let transport = Arc::new(MockTransport {
        handler: RwLock::new(None),
        shutdown_called: AtomicBool::new(false),
        expire_call: AtomicBool::new(false),
        block_init_started: None,
        block_init_release: None,
        tools_call_count: AtomicU32::new(0),
        tools_responses: vec![vec!["v0"], vec!["v1"], vec!["v2"]],
        first_list_started: Some(first_started.clone()),
        first_list_release: Some(first_release.clone()),
    });

    let client =
        McpClient::connect_transport("refresh", transport.clone(), None, ClientOptions::new("."))
            .await
            .expect("connect");

    let client_slot: Arc<OnceLock<McpClient>> = Arc::new(OnceLock::new());
    let _ = client_slot.set(client.clone());
    let observed = Arc::new(Mutex::new(Vec::<Vec<String>>::new()));
    let observed_sink = observed.clone();
    let slot_ref = client_slot.clone();
    client.set_change_handler(Arc::new(move |change| {
        if change == McpChange::Tools
            && let Some(client) = slot_ref.get()
        {
            let names = client
                .tools()
                .into_iter()
                .map(|tool| tool.name)
                .collect::<Vec<_>>();
            observed_sink.lock().expect("observed").push(names);
        }
    }));

    let handler1 = transport.handler();
    let handler2 = transport.handler();
    let task1 = tokio::spawn(async move {
        handler1
            .on_notification("notifications/tools/list_changed", None)
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), first_started.notified())
        .await
        .expect("first refresh started");

    let task2_queued = Arc::new(tokio::sync::Notify::new());
    let queued_tx = task2_queued.clone();
    let task2 = tokio::spawn(async move {
        queued_tx.notify_one();
        handler2
            .on_notification("notifications/tools/list_changed", None)
            .await;
    });
    tokio::time::timeout(Duration::from_secs(2), task2_queued.notified())
        .await
        .expect("task2 started");
    tokio::time::sleep(Duration::from_millis(20)).await;
    first_release.notify_one();

    tokio::time::timeout(Duration::from_secs(2), async {
        task1.await.expect("task1");
        task2.await.expect("task2");
    })
    .await
    .expect("refreshes complete");

    let snapshots = observed.lock().expect("observed").clone();
    assert_eq!(
        snapshots,
        vec![vec!["v1".to_owned()], vec!["v2".to_owned()]]
    );
    assert_eq!(
        client
            .tools()
            .into_iter()
            .map(|tool| tool.name)
            .collect::<Vec<_>>(),
        vec!["v2"]
    );
    client.shutdown().await;
}
