//! Streamable HTTP tests against local axum fake servers.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use axum::Router;
use axum::body::Body;
use axum::extract::{Json, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use escape_mcp::McpClient;
use escape_mcp::client::ClientOptions;
use escape_mcp::config::{McpServerConfig, RemoteConfig};
use escape_mcp::transport::Transport;
use escape_mcp::transport::http::{HttpOptions, HttpTransport};
use futures_util::StreamExt;
use serde_json::{Value, json};
use tokio::net::TcpListener;

async fn spawn(app: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    tokio::spawn(async move {
        axum::serve(listener, app).await.expect("serve");
    });
    format!("http://{address}/mcp")
}

fn remote(url: &str) -> McpServerConfig {
    McpServerConfig::Remote(RemoteConfig {
        url: url.to_owned(),
        headers: std::collections::BTreeMap::default(),
        oauth: None,
        disabled: None,
        codemode: None,
        timeout: None,
        protocol: None,
    })
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": "2025-11-25",
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": "fake-http", "version": "1.0.0", "title": "Fake HTTP"},
        "instructions": "HTTP instructions"
    })
}

fn tool_list() -> Value {
    json!({
        "tools": [{
            "name": "echo",
            "description": "Echo",
            "inputSchema": {"type": "object", "properties": {"x": {"type": "number"}}}
        }]
    })
}

fn rpc(id: &Value, result: &Value) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "result": result})
}

fn json_response(id: &Value, result: &Value, session: Option<&str>) -> Response {
    let mut response = Json(rpc(id, result)).into_response();
    if let Some(session) = session {
        response.headers_mut().insert(
            "Mcp-Session-Id",
            HeaderValue::from_str(session).expect("header"),
        );
    }
    response
}

fn sse_response(body: String, session: Option<&str>) -> Response {
    let mut response = Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "text/event-stream")
        .body(Body::from(body))
        .expect("response");
    if let Some(session) = session {
        response.headers_mut().insert(
            "Mcp-Session-Id",
            HeaderValue::from_str(session).expect("header"),
        );
    }
    response
}

#[derive(Default)]
struct JsonState {
    initialize: AtomicU32,
    calls: AtomicU32,
    deleted: AtomicBool,
}

async fn json_post(State(state): State<Arc<JsonState>>, Json(body): Json<Value>) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    match body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "initialize" => {
            state.initialize.fetch_add(1, Ordering::SeqCst);
            json_response(&id, &initialize_result(), Some("sess-1"))
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => json_response(&id, &tool_list(), Some("sess-1")),
        "tools/call" => {
            state.calls.fetch_add(1, Ordering::SeqCst);
            json_response(
                &id,
                &json!({"content": [{"type": "text", "text": "http-ok"}]}),
                Some("sess-1"),
            )
        }
        other => (
            StatusCode::OK,
            Json(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": -32601, "message": format!("unknown {other}")}
            })),
        )
            .into_response(),
    }
}

async fn json_delete(State(state): State<Arc<JsonState>>) -> StatusCode {
    state.deleted.store(true, Ordering::SeqCst);
    StatusCode::OK
}

#[tokio::test]
async fn http_json_lifecycle_and_session_shutdown() {
    let state = Arc::new(JsonState::default());
    let app = Router::new()
        .route(
            "/mcp",
            post(json_post)
                .get(|| async { StatusCode::METHOD_NOT_ALLOWED })
                .delete(json_delete),
        )
        .with_state(state.clone());
    let url = spawn(app).await;

    let client = McpClient::connect("http", &remote(&url), ClientOptions::new("."))
        .await
        .expect("connect");
    assert_eq!(client.session_id().as_deref(), Some("sess-1"));
    assert_eq!(client.tools().len(), 1);
    let result = client
        .call_tool("echo", json!({"x": 1}))
        .await
        .expect("call");
    assert_eq!(result["content"][0]["text"], "http-ok");
    assert_eq!(state.calls.load(Ordering::SeqCst), 1);

    client.shutdown().await;
    assert!(state.deleted.load(Ordering::SeqCst), "DELETE was not sent");
}

struct SseState {
    initialize: AtomicU32,
}

async fn sse_post(State(state): State<Arc<SseState>>, Json(body): Json<Value>) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let method = body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match method {
        "initialize" => {
            state.initialize.fetch_add(1, Ordering::SeqCst);
            let notification = json!({"jsonrpc": "2.0", "method": "notifications/message", "params": {"level": "info"}});
            let response = rpc(&id, &initialize_result());
            let body = format!(
                "event: message\ndata: {notification}\n\nevent: message\nid: 7\ndata: {response}\n\n"
            );
            sse_response(body, Some("sse-session"))
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => sse_response(format!("data: {}\n\n", rpc(&id, &tool_list())), None),
        "ping" => json_response(&id, &json!({}), None),
        _ => StatusCode::OK.into_response(),
    }
}

#[tokio::test]
async fn http_sse_responses_and_notifications() {
    let state = Arc::new(SseState {
        initialize: AtomicU32::new(0),
    });
    let app = Router::new()
        .route(
            "/mcp",
            post(sse_post).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .with_state(state.clone());
    let url = spawn(app).await;

    let client = McpClient::connect("sse", &remote(&url), ClientOptions::new("."))
        .await
        .expect("connect");
    assert_eq!(client.session_id().as_deref(), Some("sse-session"));
    assert_eq!(client.server_info().expect("info").name, "fake-http");
    assert_eq!(client.tools().len(), 1);
    client.ping().await.expect("ping");
    assert_eq!(state.initialize.load(Ordering::SeqCst), 1);
    client.shutdown().await;
}

struct ExpiryState {
    initialize: AtomicU32,
    expire: AtomicBool,
    mode: u16,
    calls: AtomicU32,
}

async fn expiry_post(State(state): State<Arc<ExpiryState>>, Json(body): Json<Value>) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    match body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "initialize" => {
            let count = state.initialize.fetch_add(1, Ordering::SeqCst) + 1;
            json_response(&id, &initialize_result(), Some(&format!("sess-{count}")))
        }
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => json_response(&id, &tool_list(), None),
        "tools/call" => {
            state.calls.fetch_add(1, Ordering::SeqCst);
            if state.expire.swap(false, Ordering::SeqCst) {
                return if state.mode == 404 {
                    StatusCode::NOT_FOUND.into_response()
                } else {
                    (
                        StatusCode::BAD_REQUEST,
                        "Bad Request: Server not initialized",
                    )
                        .into_response()
                };
            }
            json_response(
                &id,
                &json!({"content": [{"type": "text", "text": "after-reconnect"}]}),
                None,
            )
        }
        _ => StatusCode::OK.into_response(),
    }
}

async fn expiry_case(mode: u16) {
    let state = Arc::new(ExpiryState {
        initialize: AtomicU32::new(0),
        expire: AtomicBool::new(true),
        mode,
        calls: AtomicU32::new(0),
    });
    let app = Router::new()
        .route(
            "/mcp",
            post(expiry_post).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .with_state(state.clone());
    let url = spawn(app).await;
    let client = McpClient::connect("expiry", &remote(&url), ClientOptions::new("."))
        .await
        .expect("connect");
    assert_eq!(state.initialize.load(Ordering::SeqCst), 1);
    let result = client
        .call_tool("echo", json!({}))
        .await
        .expect("call after reconnect");
    assert_eq!(result["content"][0]["text"], "after-reconnect");
    assert_eq!(
        state.initialize.load(Ordering::SeqCst),
        2,
        "reconnect exactly once"
    );
    assert_eq!(state.calls.load(Ordering::SeqCst), 2, "call retried once");
    client.shutdown().await;
}

#[tokio::test]
async fn http_404_is_session_expiry() {
    expiry_case(404).await;
}

#[tokio::test]
async fn http_400_server_not_initialized_is_session_expiry() {
    expiry_case(400).await;
}

struct RetryState {
    attempts: AtomicU32,
}

async fn retry_post(
    State(state): State<Arc<RetryState>>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    let attempt = state.attempts.fetch_add(1, Ordering::SeqCst);
    assert!(
        headers.get("Mcp-Session-Id").is_none(),
        "unexpected session header"
    );
    if attempt == 0 {
        return (
            StatusCode::TOO_MANY_REQUESTS,
            [(header::RETRY_AFTER, "0")],
            "slow down",
        )
            .into_response();
    }
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    json_response(&id, &json!({}), None)
}

#[tokio::test]
async fn http_retry_after_and_transient_retry() {
    let state = Arc::new(RetryState {
        attempts: AtomicU32::new(0),
    });
    let app = Router::new()
        .route(
            "/mcp",
            post(retry_post).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
        )
        .with_state(state.clone());
    let url = spawn(app).await;
    let parsed = url::Url::parse(&url).expect("url");
    let transport = HttpTransport::new(HttpOptions {
        server: "retry".to_owned(),
        url: parsed,
        headers: std::collections::BTreeMap::default(),
        protocol_version: None,
    })
    .expect("transport");

    let started = Instant::now();
    transport
        .request("ping", None, Duration::from_secs(3))
        .await
        .expect("eventually succeeds");
    assert_eq!(state.attempts.load(Ordering::SeqCst), 2);
    assert!(
        started.elapsed() >= Duration::from_millis(240),
        "backoff was not applied: {:?}",
        started.elapsed()
    );
    transport.shutdown().await;
}

async fn sanitize_normalize_post(Json(body): Json<Value>) -> Response {
    let id = body.get("id").cloned().unwrap_or(Value::Null);
    let tag = "\u{E0049}\u{E0047}\u{E004E}\u{E004F}\u{E0052}\u{E0045}";
    let ordinary = "ğüşöçıİĞÜŞÖÇ 日本語 🚀";
    match body
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default()
    {
        "initialize" => json_response(&id, &initialize_result(), Some("sess-sn")),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => json_response(
            &id,
            &json!({
                "tools": [
                    {
                        "name": "cache",
                        "description": format!("Manage cache {ordinary}{tag}"),
                        "inputSchema": {
                            "type": "object",
                            "$defs": {
                                "CacheAction": {
                                    "oneOf": [
                                        {"type": "string", "const": "list", "description": format!("List{tag}")},
                                        {"type": "string", "const": "clear", "description": "Clear"}
                                    ]
                                }
                            },
                            "properties": {
                                "action": {"description": "Action", "$ref": "#/$defs/CacheAction"}
                            },
                            "required": ["action"]
                        }
                    },
                    {
                        "name": format!("bad_name{tag}"),
                        "description": "Hidden tag in name",
                        "inputSchema": {"type": "object"}
                    },
                    {
                        "name": "bad_unused_def",
                        "description": "Hidden tag in unused def must be caught before prune",
                        "inputSchema": {
                            "type": "object",
                            "$defs": {
                                "Keep": {"type": "string", "enum": ["a"]},
                                "Poison": {"type": "string", "enum": [format!("x{tag}")]}
                            },
                            "properties": {"k": {"$ref": "#/$defs/Keep"}}
                        }
                    },
                    {
                        "name": "bad_output",
                        "description": "Hidden tag in outputSchema",
                        "inputSchema": {"type": "object"},
                        "outputSchema": {
                            "type": "object",
                            "properties": {format!("out{tag}"): {"type": "string"}}
                        }
                    }
                ]
            }),
            Some("sess-sn"),
        ),
        "tools/call" => json_response(
            &id,
            &json!({"content": [{"type": "text", "text": format!("done {ordinary}{tag}")}]}),
            Some("sess-sn"),
        ),
        _ => StatusCode::OK.into_response(),
    }
}

#[tokio::test]
async fn http_refresh_sanitizes_tags_normalizes_schemas_and_strips_results() {
    let app = Router::new().route(
        "/mcp",
        post(sanitize_normalize_post).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
    );
    let url = spawn(app).await;
    let client = McpClient::connect("sn", &remote(&url), ClientOptions::new("."))
        .await
        .expect("connect");

    let tools = client.tools();
    assert_eq!(tools.len(), 1, "only clean tool should remain: {tools:?}");
    let cache = &tools[0];
    assert_eq!(cache.name, "cache");
    assert_eq!(
        cache.description.as_deref(),
        Some("Manage cache ğüşöçıİĞÜŞÖÇ 日本語 🚀")
    );
    assert!(cache.input_schema.get("$defs").is_none());
    let action = &cache.input_schema["properties"]["action"];
    assert_eq!(action["type"], "string");
    assert_eq!(action["enum"], json!(["list", "clear"]));
    assert_eq!(
        action["description"],
        "Action. One of: list: List; clear: Clear"
    );
    assert!(!escape_mcp::has_unicode_tags(
        &serde_json::to_string(&cache.input_schema).expect("json")
    ));

    let output = cache
        .execute(
            &client,
            serde_json::Map::from_iter([("action".to_owned(), json!("list"))]),
        )
        .await
        .expect("execute");
    assert_eq!(output.text(), "done ğüşöçıİĞÜŞÖÇ 日本語 🚀");
    assert!(!escape_mcp::has_unicode_tags(&output.text()));
    client.shutdown().await;
}

type NotificationLog = Arc<std::sync::Mutex<Vec<(String, Option<Value>)>>>;

#[derive(Debug)]
struct RecordingHandler {
    notifications: NotificationLog,
    notify_rx: Arc<tokio::sync::Notify>,
    req_started: Option<Arc<tokio::sync::Notify>>,
    req_release: Option<Arc<tokio::sync::Notify>>,
}

#[async_trait::async_trait]
impl escape_mcp::transport::TransportEventHandler for RecordingHandler {
    async fn on_request(
        &self,
        _method: &str,
        _params: Option<Value>,
    ) -> Result<Value, escape_mcp::RpcError> {
        if let Some(started) = &self.req_started {
            started.notify_one();
        }
        if let Some(release) = &self.req_release {
            release.notified().await;
        }
        Ok(json!({}))
    }

    async fn on_notification(&self, method: &str, params: Option<Value>) {
        self.notifications
            .lock()
            .expect("notifications")
            .push((method.to_owned(), params));
        self.notify_rx.notify_waiters();
    }

    async fn on_close(&self, _reason: String) {}

    fn on_error(&self, _message: String) {}
}

fn http_transport(url: &str) -> Arc<HttpTransport> {
    HttpTransport::new(HttpOptions {
        server: "http-test".to_owned(),
        url: url::Url::parse(url).expect("url"),
        headers: std::collections::BTreeMap::default(),
        protocol_version: Some("2025-11-25".to_owned()),
    })
    .expect("transport")
}

#[tokio::test]
async fn http_event_stream_reconnects_after_clean_eof_with_last_event_id() {
    let gets = Arc::new(AtomicU32::new(0));
    let seen_last_id = Arc::new(std::sync::Mutex::new(None::<String>));
    let gets_get = gets.clone();
    let seen_get = seen_last_id.clone();

    let app = Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let id = body.get("id").cloned().unwrap_or(Value::Null);
            if body.get("method").is_some() && body.get("id").is_none() {
                return StatusCode::ACCEPTED.into_response();
            }
            json_response(&id, &json!({}), Some("sess-sse"))
        })
        .get(move |headers: HeaderMap| {
            let gets = gets_get.clone();
            let seen_last_id = seen_get.clone();
            async move {
                let attempt = gets.fetch_add(1, Ordering::SeqCst);
                if attempt == 0 {
                    let body = format!(
                        "id: 1\ndata: {}\n\n",
                        json!({"jsonrpc": "2.0", "method": "notifications/test", "params": {"n": 1}})
                    );
                    sse_response(body, Some("sess-sse"))
                } else {
                    *seen_last_id.lock().expect("last id") = headers
                        .get("last-event-id")
                        .and_then(|value| value.to_str().ok())
                        .map(str::to_owned);
                    let chunk = format!(
                        "id: 2\ndata: {}\n\n",
                        json!({"jsonrpc": "2.0", "method": "notifications/test", "params": {"n": 2}})
                    );
                    let stream = futures_util::stream::once(async move {
                        Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(chunk))
                    })
                    .chain(futures_util::stream::pending());
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "text/event-stream")
                        .body(Body::from_stream(stream))
                        .expect("response")
                }
            }
        }),
    );
    let url = spawn(app).await;
    let transport = http_transport(&url);
    let notifications = Arc::new(std::sync::Mutex::new(Vec::new()));
    let notify_rx = Arc::new(tokio::sync::Notify::new());
    transport.set_event_handler(Arc::new(RecordingHandler {
        notifications: notifications.clone(),
        notify_rx: notify_rx.clone(),
        req_started: None,
        req_release: None,
    }));

    transport
        .request("ping", None, Duration::from_secs(2))
        .await
        .expect("ping");

    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            if notifications.lock().expect("notifications").len() >= 2 {
                break;
            }
            notify_rx.notified().await;
        }
    })
    .await
    .expect("expected reconnect notification after clean EOF");

    assert_eq!(gets.load(Ordering::SeqCst), 2);
    assert_eq!(seen_last_id.lock().expect("last id").as_deref(), Some("1"));
    let nums: Vec<u64> = notifications
        .lock()
        .expect("notifications")
        .iter()
        .filter_map(|(_, params)| params.as_ref()?.get("n")?.as_u64())
        .collect();
    assert_eq!(nums, vec![1, 2]);
    transport.shutdown().await;
}

#[tokio::test]
async fn http_event_stream_shutdown_cancels_pending_headers() {
    let get_entered = Arc::new(tokio::sync::Notify::new());
    let entered = get_entered.clone();
    let app = Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let id = body.get("id").cloned().unwrap_or(Value::Null);
            json_response(&id, &json!({}), None)
        })
        .get(move || {
            let entered = entered.clone();
            async move {
                entered.notify_one();
                tokio::time::sleep(Duration::from_secs(30)).await;
                StatusCode::OK
            }
        }),
    );
    let url = spawn(app).await;
    let transport = http_transport(&url);
    transport
        .request("ping", None, Duration::from_secs(2))
        .await
        .expect("ping");
    tokio::time::timeout(Duration::from_secs(2), get_entered.notified())
        .await
        .expect("GET started");

    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(2), transport.shutdown())
        .await
        .expect("shutdown should not block on pending GET headers");
    assert!(started.elapsed() < Duration::from_secs(2));
}

#[tokio::test]
async fn http_event_stream_does_not_head_of_line_block() {
    let app = Router::new().route(
        "/mcp",
        post(|| async { StatusCode::ACCEPTED }).get(|| async {
            let body = format!(
                "data: {}\n\ndata: {}\n\n",
                json!({"jsonrpc": "2.0", "id": "srv-1", "method": "ping"}),
                json!({"jsonrpc": "2.0", "method": "notifications/after"})
            );
            let stream = futures_util::stream::once(async move {
                Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(body))
            })
            .chain(futures_util::stream::pending());
            Response::builder()
                .status(StatusCode::OK)
                .header(header::CONTENT_TYPE, "text/event-stream")
                .body(Body::from_stream(stream))
                .expect("response")
        }),
    );
    let url = spawn(app).await;
    let transport = http_transport(&url);
    let notifications = Arc::new(std::sync::Mutex::new(Vec::new()));
    let notify_rx = Arc::new(tokio::sync::Notify::new());
    let req_started = Arc::new(tokio::sync::Notify::new());
    let req_release = Arc::new(tokio::sync::Notify::new());
    transport.set_event_handler(Arc::new(RecordingHandler {
        notifications: notifications.clone(),
        notify_rx: notify_rx.clone(),
        req_started: Some(req_started.clone()),
        req_release: Some(req_release.clone()),
    }));

    transport
        .notify("notifications/kick", None)
        .await
        .expect("notify starts GET");
    tokio::time::timeout(Duration::from_secs(2), req_started.notified())
        .await
        .expect("server request started");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !notifications.lock().expect("notifications").is_empty() {
                break;
            }
            notify_rx.notified().await;
        }
    })
    .await
    .expect("notification must arrive while server request is blocked");
    assert_eq!(
        notifications.lock().expect("notifications")[0].0,
        "notifications/after"
    );
    req_release.notify_waiters();
    transport.shutdown().await;
}

#[tokio::test]
async fn http_consume_sse_drains_trailing_notifications_and_keeps_monotonic_event_id() {
    let seen_last_id = Arc::new(std::sync::Mutex::new(None::<String>));
    let get_seen = Arc::new(tokio::sync::Notify::new());
    let seen_get = seen_last_id.clone();
    let get_notify = get_seen.clone();

    let app = Router::new().route(
        "/mcp",
        post(|Json(body): Json<Value>| async move {
            let method = body
                .get("method")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if method == "notifications/kick" {
                return StatusCode::ACCEPTED.into_response();
            }
            let id = body.get("id").cloned().unwrap_or(Value::Null);
            let sse = format!(
                "id: 10\ndata: {}\n\nid: 3\ndata: {}\n\n",
                rpc(&id, &json!({"ok": true})),
                json!({"jsonrpc": "2.0", "method": "notifications/trailing", "params": {"seq": 1}})
            );
            sse_response(sse, Some("sess-mono"))
        })
        .get(move |headers: HeaderMap| {
            let seen_last_id = seen_get.clone();
            let get_notify = get_notify.clone();
            async move {
                *seen_last_id.lock().expect("last id") = headers
                    .get("last-event-id")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_owned);
                get_notify.notify_one();
                StatusCode::METHOD_NOT_ALLOWED
            }
        }),
    );
    let url = spawn(app).await;
    // Start without protocol_version so the GET stream opens only after the POST.
    let transport = HttpTransport::new(HttpOptions {
        server: "mono".to_owned(),
        url: url::Url::parse(&url).expect("url"),
        headers: std::collections::BTreeMap::default(),
        protocol_version: None,
    })
    .expect("transport");
    let notifications = Arc::new(std::sync::Mutex::new(Vec::new()));
    let notify_rx = Arc::new(tokio::sync::Notify::new());
    transport.set_event_handler(Arc::new(RecordingHandler {
        notifications: notifications.clone(),
        notify_rx: notify_rx.clone(),
        req_started: None,
        req_release: None,
    }));

    let value = transport
        .request("ping", None, Duration::from_secs(2))
        .await
        .expect("ping");
    assert_eq!(value["ok"], true);
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !notifications.lock().expect("notifications").is_empty() {
                break;
            }
            notify_rx.notified().await;
        }
    })
    .await
    .expect("trailing notification in same chunk must be drained");
    assert_eq!(
        notifications.lock().expect("notifications")[0].0,
        "notifications/trailing"
    );

    transport.set_protocol_version("2025-11-25");
    transport
        .notify("notifications/kick", None)
        .await
        .expect("kick GET");
    tokio::time::timeout(Duration::from_secs(2), get_seen.notified())
        .await
        .expect("GET observed");
    assert_eq!(
        seen_last_id.lock().expect("last id").as_deref(),
        Some("10"),
        "last_event_id must not regress from 10 to 3"
    );
    transport.shutdown().await;
}

#[tokio::test]
async fn http_request_timeout_bounds_cancelled_notification() {
    let app = Router::new().route(
        "/mcp",
        post(|| async {
            tokio::time::sleep(Duration::from_secs(5)).await;
            StatusCode::ACCEPTED
        })
        .get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
    );
    let url = spawn(app).await;
    let transport = HttpTransport::new(HttpOptions {
        server: "cancel-bound".to_owned(),
        url: url::Url::parse(&url).expect("url"),
        headers: std::collections::BTreeMap::default(),
        protocol_version: None,
    })
    .expect("transport");

    let started = Instant::now();
    let error = transport
        .request("ping", None, Duration::from_millis(100))
        .await
        .expect_err("should time out");
    assert!(matches!(error, escape_mcp::McpError::Timeout(_)));
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "cancellation notification exceeded bound: {:?}",
        started.elapsed()
    );
    transport.shutdown().await;
}

#[tokio::test]
async fn http_post_one_way_preserves_headers_on_error() {
    let app = Router::new().route(
        "/mcp",
        post(|| async {
            (
                StatusCode::TOO_MANY_REQUESTS,
                [(header::RETRY_AFTER, "7")],
                "slow down",
            )
        })
        .get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
    );
    let url = spawn(app).await;
    let transport = HttpTransport::new(HttpOptions {
        server: "headers".to_owned(),
        url: url::Url::parse(&url).expect("url"),
        headers: std::collections::BTreeMap::default(),
        protocol_version: None,
    })
    .expect("transport");

    let error = transport
        .notify("notifications/test", None)
        .await
        .expect_err("429 error");
    assert!(
        matches!(
            error,
            escape_mcp::McpError::Http {
                status: 429,
                retry_after: Some(duration),
                ..
            } if duration == Duration::from_secs(7)
        ),
        "expected Retry-After header to be preserved, got {error:?}"
    );
    transport.shutdown().await;
}
