
#[tokio::test]
async fn automation_honest_rejections_and_not_found_errors() {
    let h = harness(true).await;
    let app = router(h.state);

    // Code mode action is rejected honestly (400 InvalidRequestError).
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "code job",
            "trigger": { "type": "every", "every": "1 minute" },
            "action": { "type": "code", "code": "return 1;" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    // Event trigger is rejected honestly (400 InvalidRequestError).
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "event job",
            "trigger": { "type": "event", "server": "srv", "event": "ping" },
            "action": { "type": "prompt", "prompt": "hi" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "InvalidRequestError");

    // Cross-project target session -> 403 ForbiddenError.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "cross project",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "hi", "to": { "session": SESSION_OTHER } }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ForbiddenError");

    // Unknown session -> 404 SessionNotFoundError.
    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": "ses_missing",
            "name": "bad session",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "hi" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "SessionNotFoundError");

    // Missing automation -> 404 AutomationNotFoundError across every item route.
    for (method, suffix) in [
        (Method::GET, ""),
        (Method::PATCH, ""),
        (Method::DELETE, ""),
        (Method::POST, "/pause"),
        (Method::POST, "/resume"),
        (Method::POST, "/run"),
        (Method::GET, "/runs"),
    ] {
        let body = (method == Method::PATCH).then(|| json!({"name": "x"}));
        let (status, resp) = call(
            &app,
            method,
            &format!("/api/experimental/automation/aut_missing{suffix}"),
            body,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{resp:?}");
        assert_eq!(resp.unwrap()["_tag"], "AutomationNotFoundError");
    }
}

#[tokio::test]
async fn automation_disabled_returns_403_hides_list_and_omits_command() {
    let h = harness(false).await;
    let app = router(h.state);

    let (status, body) = call(
        &app,
        Method::POST,
        "/api/experimental/automation",
        Some(json!({
            "sessionID": SESSION,
            "name": "blocked",
            "trigger": { "type": "every", "every": "5 minutes" },
            "action": { "type": "prompt", "prompt": "hi" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body:?}");
    assert_eq!(body.unwrap()["_tag"], "ForbiddenError");

    // Seed a row directly to confirm GET hides disabled dirs while DELETE still reaches it.
    let seeded = h
        .store
        .create_automation(escape_store::NewAutomation {
            id: None,
            project_id: escape_types::ProjectId::from_wire("prj_auto_main"),
            session_id: Some(escape_types::SessionId::from_wire(SESSION)),
            directory: h.directory.to_string_lossy().into_owned(),
            name: "existing".to_owned(),
            trigger: escape_types::AutomationTrigger::Every {
                every: "5 minutes".to_owned(),
                tz: Some("UTC".to_owned()),
            },
            tz: "UTC".to_owned(),
            action: escape_types::AutomationAction::Prompt {
                prompt: "hi".to_owned(),
                to: escape_types::AutomationTarget::Session(escape_types::SessionTarget {
                    session: escape_types::SessionId::from_wire(SESSION),
                }),
            },
            status: escape_types::AutomationStatus::Active,
            next_due_at: Some(now_millis() + 60_000),
            expires_at: None,
            state: None,
            event_position: None,
            time_created: now_millis(),
        })
        .await
        .unwrap();

    let (status, body) = call(&app, Method::GET, "/api/experimental/automation", None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body.unwrap()["data"].as_array().unwrap().is_empty());

    let (status, body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(status, StatusCode::OK);
    let commands = body.unwrap()["data"].as_array().unwrap().clone();
    assert!(
        !commands.iter().any(|cmd| cmd["name"] == "automation"),
        "disabled automations must hide /automation command"
    );

    let (status, _) = call(
        &app,
        Method::DELETE,
        &format!("/api/experimental/automation/{}", seeded.id.as_str()),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    drop(h.automations);
}

#[tokio::test]
async fn automation_routes_require_service_503() {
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
        std::env::temp_dir(),
    )
    .without_web_dist();
    let app = router(state);

    for (method, uri, body) in [
        (Method::GET, "/api/experimental/automation", None),
        (
            Method::POST,
            "/api/experimental/automation",
            Some(json!({
                "name": "x",
                "trigger": { "type": "every", "every": "5 minutes" },
                "action": { "type": "prompt", "prompt": "hi" }
            })),
        ),
        (Method::GET, "/api/experimental/automation/aut_x", None),
        (
            Method::PATCH,
            "/api/experimental/automation/aut_x",
            Some(json!({"name": "y"})),
        ),
        (Method::DELETE, "/api/experimental/automation/aut_x", None),
        (
            Method::POST,
            "/api/experimental/automation/aut_x/pause",
            None,
        ),
        (
            Method::POST,
            "/api/experimental/automation/aut_x/resume",
            None,
        ),
        (Method::POST, "/api/experimental/automation/aut_x/run", None),
        (Method::GET, "/api/experimental/automation/aut_x/runs", None),
    ] {
        let (status, resp) = call(&app, method, uri, body).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{uri}");
        assert_eq!(resp.unwrap()["_tag"], "ServiceUnavailableError", "{uri}");
    }
}

#[tokio::test]
async fn automation_slash_command_is_listed_and_expanded() {
    let h = harness(true).await;
    let app = router(h.state);

    let (status, body) = call(&app, Method::GET, "/api/command", None).await;
    assert_eq!(status, StatusCode::OK);
    let commands = body.unwrap()["data"].as_array().unwrap().clone();
    let found = commands
        .iter()
        .find(|cmd| cmd["name"] == "automation")
        .expect("/automation command should be exposed when enabled");
    assert!(found["description"].is_string());

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{SESSION}/command"),
        Some(json!({ "name": "automation", "text": "remind me every hour" })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let page = h
        .store
        .list_messages(MessageQuery {
            session_id: SESSION.to_owned(),
            limit: 10,
            order: Order::Asc,
            cursor: None,
            kind: Some("user".to_owned()),
        })
        .await
        .unwrap();
    let text = page.items[0]["text"].as_str().unwrap();
    assert!(
        text.contains(AUTOMATION_COMMAND_PROMPT),
        "user message must expand AUTOMATION_COMMAND_PROMPT: {text}"
    );
    assert!(text.contains("remind me every hour"), "{text}");
}
