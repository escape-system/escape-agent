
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
