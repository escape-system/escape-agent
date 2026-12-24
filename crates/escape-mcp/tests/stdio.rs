//! End-to-end tests against the fake stdio MCP server.

use std::collections::BTreeMap;
use std::path::PathBuf;

use escape_mcp::client::ClientOptions;
use escape_mcp::config::{LocalConfig, McpServerConfig};
use escape_mcp::error::McpError;
use escape_mcp::tool::McpContent;
use escape_mcp::{McpClient, McpStatus};
use serde_json::{Map, Value, json};

fn fake_server() -> McpServerConfig {
    McpServerConfig::Local(LocalConfig {
        command: vec![env!("CARGO_BIN_EXE_escape-mcp-fake-server").to_owned()],
        cwd: None,
        environment: BTreeMap::new(),
        disabled: None,
        codemode: None,
        timeout: None,
        protocol: None,
    })
}

fn arguments(value: Value) -> Map<String, Value> {
    match value {
        Value::Object(map) => map,
        other => panic!("expected object, got {other}"),
    }
}

#[tokio::test]
#[allow(
    clippy::too_many_lines,
    reason = "one end-to-end test walks the whole stdio lifecycle in order"
)]
async fn stdio_initialize_catalogs_calls_and_shutdown() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let events = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = events.clone();
    let mut options = ClientOptions::new(directory.clone());
    options.status_handler = Some(std::sync::Arc::new(move |event| {
        sink.lock().expect("events").push(event.status);
    }));
    let client = McpClient::connect("fake", &fake_server(), options)
        .await
        .expect("connect");
    assert_eq!(client.status(), McpStatus::Connected);
    assert_eq!(
        *events.lock().expect("events"),
        vec![McpStatus::Pending, McpStatus::Connected]
    );
    assert_eq!(client.protocol_version().as_deref(), Some("2025-11-25"));
    let info = client.server_info().expect("server info");
    assert_eq!(info.name, "fake-mcp");
    assert_eq!(info.title.as_deref(), Some("Fake MCP Server"));
    assert_eq!(
        client.instructions().as_deref(),
        Some("Fake server instructions.\nSecond line.")
    );
    assert!(client.pid().is_some());

    // tools/list pagination followed to the end; the schema-less tool is dropped.
    let tools = client.tools();
    let names: Vec<&str> = tools.iter().map(|tool| tool.name.as_str()).collect();
    assert_eq!(names, ["echo", "fail", "media", "structured"]);
    let echo = tools.iter().find(|tool| tool.name == "echo").expect("echo");
    assert_eq!(echo.effective_name, "fake_echo");
    assert_eq!(echo.namespace, "fake");
    assert_eq!(
        echo.schema()["properties"]["expectation"]["type"],
        json!("object")
    );

    // expectation is stripped before dispatch.
    let output = echo
        .execute(
            &client,
            arguments(json!({
                "value": "hi",
                "expectation": {"why": "test", "expect_seconds": 5, "intervene_after_seconds": 10}
            })),
        )
        .await
        .expect("echo");
    assert_eq!(output.text(), r#"echo:{"value":"hi"}"#);

    let fail = tools.iter().find(|tool| tool.name == "fail").expect("fail");
    let error = fail
        .execute(&client, Map::new())
        .await
        .expect_err("fail tool");
    assert!(matches!(
        error,
        McpError::ToolReturnedError { ref message, .. } if message == "boom from fake server"
    ));

    let media = tools
        .iter()
        .find(|tool| tool.name == "media")
        .expect("media");
    let mapped = media.execute(&client, Map::new()).await.expect("media");
    assert_eq!(mapped.content.len(), 5);
    assert_eq!(
        mapped.content[0],
        McpContent::Text {
            text: "text part".to_owned()
        }
    );
    assert_eq!(
        mapped.content[1],
        McpContent::Media {
            data: "aW1n".to_owned(),
            mime_type: "image/png".to_owned(),
            uri: None
        }
    );
    assert_eq!(
        mapped.content[4],
        McpContent::Text {
            text: "inline text".to_owned()
        }
    );

    let structured = tools
        .iter()
        .find(|tool| tool.name == "structured")
        .expect("structured");
    let mapped = structured
        .execute(&client, Map::new())
        .await
        .expect("structured");
    assert_eq!(mapped.structured, Some(json!({"ok": true, "count": 2})));
    assert_eq!(mapped.text(), "");

    // roots/list is answered by the client, not the fake server.
    let roots = client
        .call_tool("roots", json!({}))
        .await
        .expect("roots call");
    let text = roots["content"][0]["text"].as_str().expect("roots text");
    assert!(text.contains("file:"), "roots text was {text}");
    assert!(text.contains("escape-mcp"), "roots text was {text}");

    let resources = client.refresh_resources().await.expect("resources");
    assert_eq!(resources.len(), 1);
    assert_eq!(client.resource_templates().len(), 1);
    let read = client
        .read_resource("file:///fake.txt")
        .await
        .expect("read")
        .expect("resources capability");
    assert_eq!(read["contents"][0]["text"], "fake contents");

    let prompts = client.refresh_prompts().await.expect("prompts");
    assert_eq!(prompts.len(), 1);
    let prompt = client
        .get_prompt("greet", Some(json!({"who": "Ada"})))
        .await
        .expect("prompt");
    assert_eq!(prompt["messages"][0]["content"]["text"], json!("hello Ada"));

    client.ping().await.expect("ping");

    client.shutdown().await;
    assert_eq!(client.status(), McpStatus::Disabled);
    let error = client.ping().await.expect_err("shut down");
    assert!(matches!(error, McpError::NotConnected { .. }));
}

#[tokio::test]
async fn stdio_tool_call_error_is_typed() {
    let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let client = McpClient::connect("fake", &fake_server(), ClientOptions::new(directory))
        .await
        .expect("connect");
    let error = client
        .call_tool("does-not-exist", json!({}))
        .await
        .expect_err("unknown tool");
    assert!(matches!(
        error,
        McpError::ToolCall { ref tool, .. } if tool == "does-not-exist"
    ));
    client.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_stalled_child_request_and_shutdown_are_bounded() {
    use std::time::{Duration, Instant};

    use escape_mcp::transport::Transport;
    use escape_mcp::transport::stdio::{StdioOptions, StdioTransport};

    let transport = StdioTransport::spawn(StdioOptions {
        server: "stalled".to_owned(),
        command: vec!["sh".to_owned(), "-c".to_owned(), "exec sleep 30".to_owned()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        environment: BTreeMap::new(),
    })
    .expect("spawn");

    // Fill the child's stdin pipe buffer and the transport's outgoing queue.
    let pad = "x".repeat(64 * 1024);
    let mut filled = false;
    for _ in 0..128 {
        if tokio::time::timeout(
            Duration::from_millis(25),
            transport.notify("notifications/pad", Some(json!({"pad": pad}))),
        )
        .await
        .is_err()
        {
            filled = true;
            break;
        }
    }
    assert!(filled, "expected outgoing queue to fill when child stalls");

    let started = Instant::now();
    let error = tokio::time::timeout(
        Duration::from_secs(2),
        transport.request("ping", None, Duration::from_millis(100)),
    )
    .await
    .expect("request must not hang")
    .expect_err("request should time out");
    assert!(matches!(error, McpError::Timeout(_)), "got {error:?}");
    assert!(started.elapsed() < Duration::from_secs(2));

    tokio::time::timeout(Duration::from_secs(6), transport.shutdown())
        .await
        .expect("shutdown must not hang");
}

#[cfg(unix)]
#[tokio::test(flavor = "current_thread")]
async fn stdio_drop_does_not_block_runtime_worker() {
    use std::sync::Arc;
    use std::time::{Duration, Instant};

    use async_trait::async_trait;
    use escape_mcp::error::RpcError;
    use escape_mcp::transport::stdio::{StdioOptions, StdioTransport};
    use escape_mcp::transport::{Transport, TransportEventHandler};

    #[derive(Debug)]
    struct ReadyHandler(Arc<tokio::sync::Notify>);

    #[async_trait]
    impl TransportEventHandler for ReadyHandler {
        async fn on_request(
            &self,
            _method: &str,
            _params: Option<Value>,
        ) -> Result<Value, RpcError> {
            Ok(json!({}))
        }

        async fn on_notification(&self, method: &str, _params: Option<Value>) {
            if method == "ready" {
                self.0.notify_one();
            }
        }

        async fn on_close(&self, _reason: String) {}

        fn on_error(&self, _message: String) {}
    }

    let ready = Arc::new(tokio::sync::Notify::new());
    let transport = StdioTransport::spawn(StdioOptions {
        server: "ignore-term".to_owned(),
        command: vec![
            "sh".to_owned(),
            "-c".to_owned(),
            "read -r _line; trap '' TERM; printf '{\"jsonrpc\":\"2.0\",\"method\":\"ready\"}\\n'; exec sleep 30"
                .to_owned(),
        ],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        environment: BTreeMap::new(),
    })
    .expect("spawn");
    transport.set_event_handler(Arc::new(ReadyHandler(ready.clone())));
    transport.notify("go", None).await.expect("trigger ready");
    tokio::time::timeout(Duration::from_secs(2), ready.notified())
        .await
        .expect("child ready");

    let started = Instant::now();
    drop(transport);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "Drop blocked runtime worker for {:?}",
        started.elapsed()
    );
}

#[cfg(unix)]
#[tokio::test]
async fn stdio_notifications_are_serialized_in_arrival_order() {
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    use async_trait::async_trait;
    use escape_mcp::error::RpcError;
    use escape_mcp::transport::stdio::{StdioOptions, StdioTransport};
    use escape_mcp::transport::{Transport, TransportEventHandler};

    #[derive(Debug)]
    struct OrderedHandler {
        seen: Arc<Mutex<Vec<u64>>>,
        done: Arc<tokio::sync::Notify>,
    }

    #[async_trait]
    impl TransportEventHandler for OrderedHandler {
        async fn on_request(
            &self,
            _method: &str,
            _params: Option<Value>,
        ) -> Result<Value, RpcError> {
            Ok(json!({}))
        }

        async fn on_notification(&self, _method: &str, params: Option<Value>) {
            let seq = params
                .and_then(|value| value.get("seq").and_then(Value::as_u64))
                .expect("seq");
            if seq == 0 {
                tokio::time::sleep(Duration::from_millis(40)).await;
            }
            let mut seen = self.seen.lock().expect("seen");
            seen.push(seq);
            if seen.len() == 4 {
                self.done.notify_one();
            }
        }

        async fn on_close(&self, _reason: String) {}

        fn on_error(&self, _message: String) {}
    }

    let seen = Arc::new(Mutex::new(Vec::new()));
    let done = Arc::new(tokio::sync::Notify::new());
    let script = concat!(
        "read -r _line; ",
        "printf '{\"jsonrpc\":\"2.0\",\"method\":\"n\",\"params\":{\"seq\":0}}\\n'; ",
        "printf '{\"jsonrpc\":\"2.0\",\"method\":\"n\",\"params\":{\"seq\":1}}\\n'; ",
        "printf '{\"jsonrpc\":\"2.0\",\"method\":\"n\",\"params\":{\"seq\":2}}\\n'; ",
        "printf '{\"jsonrpc\":\"2.0\",\"method\":\"n\",\"params\":{\"seq\":3}}\\n'; ",
        "sleep 5"
    );
    let transport = StdioTransport::spawn(StdioOptions {
        server: "ordered".to_owned(),
        command: vec!["sh".to_owned(), "-c".to_owned(), script.to_owned()],
        cwd: PathBuf::from(env!("CARGO_MANIFEST_DIR")),
        environment: BTreeMap::new(),
    })
    .expect("spawn");
    transport.set_event_handler(Arc::new(OrderedHandler {
        seen: seen.clone(),
        done: done.clone(),
    }));
    // Trigger emission after handler installation so no notification races registration.
    transport
        .notify("go", None)
        .await
        .expect("trigger notifications");
    tokio::time::timeout(Duration::from_secs(2), done.notified())
        .await
        .expect("all notifications delivered");
    assert_eq!(*seen.lock().expect("seen"), vec![0, 1, 2, 3]);
    transport.shutdown().await;
}
