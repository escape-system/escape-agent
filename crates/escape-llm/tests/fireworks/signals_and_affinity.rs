
#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn signals_api_verifies_account_validates_payloads_and_forwards_upstream_errors() {
    let seen_batch = Arc::new(Mutex::new(None::<Value>));
    let seen_batch_cb = Arc::clone(&seen_batch);
    let app = Router::new()
        .route(
            "/verifyApiKey",
            get(|headers: HeaderMap| async move {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("");
                if auth != "Bearer fw_sig_key" {
                    return Response::builder()
                        .status(StatusCode::UNAUTHORIZED)
                        .body(Body::from("invalid key"))
                        .expect("response");
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header("x-fireworks-account-id", "accounts/acme-dev")
                    .body(Body::empty())
                    .expect("response")
            }),
        )
        .route(
            "/v1/accounts/acme-dev/signals:batch",
            post(move |headers: HeaderMap, body: Bytes| {
                let auth = headers
                    .get(header::AUTHORIZATION)
                    .and_then(|v| v.to_str().ok())
                    .unwrap_or("")
                    .to_owned();
                let payload: Value = serde_json::from_slice(&body).expect("batch json");
                *seen_batch_cb.lock().expect("lock") = Some(payload);
                async move {
                    if auth == "Bearer fw_custom_role" {
                        return Response::builder()
                            .status(StatusCode::FORBIDDEN)
                            .body(Body::from("custom role unsupported"))
                            .expect("response");
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from("{}"))
                        .expect("response")
                }
            }),
        );
    let base = spawn_mock(app).await;
    let http = reqwest::Client::new();

    let account = verify_account_id(&http, &format!("{base}/inference/v1"), "fw_sig_key")
        .await
        .expect("verify account");
    assert_eq!(account, "acme-dev");

    let valid = vec![
        FireworksSignal {
            session_id: Some("ses_1".to_owned()),
            trace_id: None,
            external_event_id: "evt_1".to_owned(),
            signal_name: "task_passed".to_owned(),
            value: SignalValue::Bool(true),
        },
        FireworksSignal {
            session_id: None,
            trace_id: Some("tr_1".to_owned()),
            external_event_id: "evt_2".to_owned(),
            signal_name: "judge_score".to_owned(),
            value: SignalValue::Double(0.95),
        },
    ];
    send_signals(&http, &base, "fw_sig_key", "accounts/acme-dev", &valid)
        .await
        .expect("send valid batch");
    let captured = seen_batch.lock().expect("lock").clone().expect("batch");
    assert_eq!(captured["signals"][0]["value"], json!({"bool_value": true}));
    assert_eq!(
        captured["signals"][1]["value"],
        json!({"double_value": 0.95})
    );

    // Upstream 403 preserved honestly.
    let err_403 = send_signals(&http, &base, "fw_custom_role", "acme-dev", &valid)
        .await
        .expect_err("expected 403");
    assert!(
        matches!(err_403, escape_llm::LlmError::Http { status: 403, .. }),
        "unexpected error: {err_403:?}"
    );

    // Local validation rejects missing target, NaN double, and >100 batch.
    let missing_target = FireworksSignal {
        session_id: None,
        trace_id: None,
        external_event_id: "evt_3".to_owned(),
        signal_name: "x".to_owned(),
        value: SignalValue::Int(1),
    };
    assert!(missing_target.validate().is_err());

    let nan_signal = FireworksSignal {
        session_id: Some("ses_1".to_owned()),
        trace_id: None,
        external_event_id: "evt_4".to_owned(),
        signal_name: "score".to_owned(),
        value: SignalValue::Double(f64::NAN),
    };
    assert!(nan_signal.validate().is_err());

    let too_many: Vec<FireworksSignal> = (0..=MAX_SIGNALS_BATCH)
        .map(|i| FireworksSignal {
            session_id: Some("ses_1".to_owned()),
            trace_id: None,
            external_event_id: format!("evt_{i}"),
            signal_name: "ok".to_owned(),
            value: SignalValue::Int(i64::try_from(i).unwrap_or(0)),
        })
        .collect();
    assert!(
        send_signals(&http, &base, "fw_sig_key", "acme-dev", &too_many)
            .await
            .is_err()
    );
}

#[tokio::test]
async fn gateway_affinity_flags_responses_cost_details_and_custom_key_header() {
    let seen = Arc::new(Mutex::new(Vec::<(String, String)>::new()));
    let seen_cb = Arc::clone(&seen);
    let app = Router::new().route(
        "/v1/responses",
        post(move |headers: HeaderMap| {
            let captured: Vec<(String, String)> = headers
                .iter()
                .filter_map(|(k, v)| {
                    v.to_str()
                        .ok()
                        .map(|val| (k.as_str().to_ascii_lowercase(), val.to_owned()))
                })
                .collect();
            *seen_cb.lock().expect("lock") = captured;
            let sse = concat!(
                "event: response.created\n",
                "data: {\"type\":\"response.created\",\"response\":{\"model\":\"gpt-5.4\"}}\n\n",
                "event: response.output_text.delta\n",
                "data: {\"type\":\"response.output_text.delta\",\"output_index\":0,\"delta\":\"ok\"}\n\n",
                "event: response.completed\n",
                "data: {\"type\":\"response.completed\",\"response\":{\"model\":\"gpt-5.4\",",
                "\"usage\":{\"input_tokens\":5,\"output_tokens\":2,\"total_tokens\":7,",
                "\"cost\":0.004,\"cost_details\":{\"input\":0.001,\"output\":0.003}}}}\n\n"
            );
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from(sse))
                    .expect("response")
            }
        }),
    );
    let base = spawn_mock(app).await;

    let mut model = builtin_catalog()
        .resolve("fireworks-ai/auto")
        .expect("resolve");
    model.provider.id = "litellm-proxy".to_owned();
    model.protocol = Protocol::OpenAiResponses;
    model.base_url = format!("{base}/v1");
    let mut settings = model.model.settings.as_deref().cloned().unwrap_or_default();
    settings.insert("fireworksGateway".to_owned(), Value::Bool(true));
    model.model.settings = Some(Arc::new(settings));

    let mut req = LlmRequest::new(model);
    req.messages.push(LlmMessage::user("hi"));
    req.options = LlmOptions {
        api_key: Some("virtual_key".to_owned()),
        cache_key: Some("ses_litellm_1".to_owned()),
        ..LlmOptions::default()
    };

    let client = LlmClient::new().expect("client");
    let mut stream = client.stream(req).await.expect("stream");
    let mut events = Vec::new();
    while let Some(ev) = stream.next().await {
        events.push(ev);
    }

    let hdrs: BTreeMap<String, String> = seen.lock().expect("lock").iter().cloned().collect();
    assert_eq!(
        hdrs.get("x-fireworks-session-id").map(String::as_str),
        Some("ses_litellm_1")
    );
    assert_eq!(
        hdrs.get("x-session-affinity").map(String::as_str),
        Some("ses_litellm_1")
    );
    assert!(events.iter().any(|ev| matches!(
        ev,
        LlmEvent::ResponseMeta { served_model: Some(m), .. } if m == "gpt-5.4"
    )));
    let usage = events
        .iter()
        .find_map(|ev| match ev {
            LlmEvent::Finish { usage, .. } => Some(usage),
            _ => None,
        })
        .expect("finish usage");
    assert_eq!(usage.cost, Some(0.004));
    assert_eq!(
        usage
            .cost_details
            .as_ref()
            .and_then(|d| d.get("output"))
            .and_then(Value::as_f64),
        Some(0.003)
    );
}
