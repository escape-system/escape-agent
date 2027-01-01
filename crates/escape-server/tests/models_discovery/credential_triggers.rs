
async fn start_recording_models_server(
    status: StatusCode,
    delay: std::time::Duration,
    body: &'static str,
) -> (
    String,
    Arc<tokio::sync::Mutex<Vec<(String, Option<String>)>>>,
) {
    let seen = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let seen_clone = Arc::clone(&seen);
    let app = Router::new().fallback(any(move |req: Request<Body>| {
        let seen = Arc::clone(&seen_clone);
        async move {
            let path = req.uri().path().to_owned();
            let auth = req
                .headers()
                .get(axum::http::header::AUTHORIZATION)
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            seen.lock().await.push((path, auth));
            if !delay.is_zero() {
                tokio::time::sleep(delay).await;
            }
            Response::builder()
                .status(status)
                .header(CONTENT_TYPE, "application/json")
                .body(Body::from(body))
                .unwrap()
        }
    }));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (format!("http://{addr}"), seen)
}

async fn wait_for_refreshed_event(
    rx: &mut tokio::sync::broadcast::Receiver<Arc<escape_types::EventEnvelope>>,
) {
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            match rx.recv().await {
                Ok(event) if event.kind == "models-dev.refreshed" => return,
                Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {}
                Err(err) => panic!("event bus closed before models-dev.refreshed: {err}"),
            }
        }
    })
    .await
    .expect("timed out waiting for models-dev.refreshed event");
}

#[tokio::test]
async fn connect_key_triggers_non_blocking_background_discovery() {
    let delay = std::time::Duration::from_millis(250);
    let (fake_origin, seen) = start_recording_models_server(
        StatusCode::OK,
        delay,
        r#"{"object":"list","data":[{"id":"k3.2-flash","name":"K3.2 Flash"}]}"#,
    )
    .await;

    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom": {
                    "settings": {"baseURL": format!("{fake_origin}/v1")}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = load_config(cfg_dir.path());
    let catalog = Catalog::from_snapshot(CUSTOM_OPENAI_SNAPSHOT).unwrap();
    let state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        config,
        catalog,
        cfg_dir.path(),
    );
    let mut events = state.bus().subscribe();
    let app = router(state);

    let started = std::time::Instant::now();
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/integration/custom/connect/key",
        Some(json!({"key": "sk-connect-test"})),
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(
        elapsed < delay,
        "connect_key must return 204 without blocking on discovery (elapsed {elapsed:?}, delay {delay:?})"
    );

    wait_for_refreshed_event(&mut events).await;

    let recorded = seen.lock().await.clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].0, "/v1/models");
    assert_eq!(recorded[0].1.as_deref(), Some("Bearer sk-connect-test"));

    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(
        model_visible(&body, "custom", "k3.2-flash"),
        "discovered model must become visible after connect_key: {body}"
    );
}

#[tokio::test]
async fn activate_credential_triggers_discovery_and_failure_keeps_204() {
    let (fake_origin, seen) = start_recording_models_server(
        StatusCode::OK,
        std::time::Duration::from_millis(200),
        r#"{"object":"list","data":[{"id":"k3.2-flash","name":"K3.2 Flash"}]}"#,
    )
    .await;

    let cfg_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        cfg_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom": {
                    "settings": {"baseURL": format!("{fake_origin}/v1")}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let config = load_config(cfg_dir.path());
    let catalog = Catalog::from_snapshot(CUSTOM_OPENAI_SNAPSHOT).unwrap();
    let state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        config,
        catalog,
        cfg_dir.path(),
    );
    let mut events = state.bus().subscribe();
    let app = router(state);

    for (id, key, activate) in [("cred_one", "sk-one", true), ("cred_two", "sk-two", false)] {
        let (status, body) = call(
            &app,
            Method::POST,
            "/api/credential",
            Some(json!({
                "id": id,
                "integrationID": "custom",
                "value": {"type": "key", "key": key},
                "activate": activate
            })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{body}");
    }
    assert!(
        seen.lock().await.is_empty(),
        "creating credentials without activate endpoint must not run discovery"
    );

    let started = std::time::Instant::now();
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/credential/cred_two/activate",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{body}");
    assert!(started.elapsed() < std::time::Duration::from_millis(200));

    wait_for_refreshed_event(&mut events).await;
    let recorded = seen.lock().await.clone();
    assert_eq!(recorded.len(), 1, "{recorded:?}");
    assert_eq!(recorded[0].1.as_deref(), Some("Bearer sk-two"));

    let (status, body) = call(&app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(model_visible(&body, "custom", "k3.2-flash"));

    // Failing discovery server must still return 204 immediately and emit no refresh.
    let (fail_origin, _) = start_recording_models_server(
        StatusCode::INTERNAL_SERVER_ERROR,
        std::time::Duration::from_millis(200),
        r#"{"error":"boom"}"#,
    )
    .await;
    let fail_dir = tempfile::tempdir().unwrap();
    std::fs::write(
        fail_dir.path().join("escape.json"),
        json!({
            "providers": {
                "custom": {
                    "settings": {"baseURL": format!("{fail_origin}/v1")}
                }
            }
        })
        .to_string(),
    )
    .unwrap();
    let fail_state = test_state(
        Arc::new(Store::open_memory().await.unwrap()),
        load_config(fail_dir.path()),
        Catalog::from_snapshot(CUSTOM_OPENAI_SNAPSHOT).unwrap(),
        fail_dir.path(),
    );
    let mut fail_events = fail_state.bus().subscribe();
    let fail_app = router(fail_state);
    let started = std::time::Instant::now();
    let (status, _) = call(
        &fail_app,
        Method::POST,
        "/api/integration/custom/connect/key",
        Some(json!({"key": "sk-fail"})),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    assert!(started.elapsed() < std::time::Duration::from_millis(200));
    let unexpected = tokio::time::timeout(std::time::Duration::from_millis(400), async {
        loop {
            match fail_events.recv().await {
                Ok(event) if event.kind == "models-dev.refreshed" => return true,
                Ok(_) => {}
                Err(_) => return false,
            }
        }
    })
    .await;
    assert!(
        unexpected.is_err(),
        "failed discovery must not publish models-dev.refreshed"
    );
}
