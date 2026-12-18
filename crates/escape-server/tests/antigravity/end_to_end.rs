use std::sync::Arc;
use std::sync::atomic::Ordering;

use axum::Router;
use axum::http::{Method, StatusCode};
use escape_antigravity::{
    ANTIGRAVITY_METHOD_ID, ANTIGRAVITY_PROVIDER_ID, AntigravityTokenExchange,
    overlay_catalog_models,
};
use escape_llm::{Catalog, LlmClient, LlmEvent, LlmMessage, LlmRequest};
use escape_runtime::ToolProvider;
use escape_server::data::antigravity_tools::AntigravityToolProvider;
use escape_server::router;
use escape_tools::ToolContext;
use escape_types::{ProjectId, SessionId, SessionInfo, SessionLocation, SessionTimes, Tokens};
use futures_util::StreamExt;
use serde_json::{Value, json};

use crate::support::{TestHarness, call, setup_harness};

async fn verify_oauth_connect_flow(app: &Router) {
    // 1. Google integration exposes Antigravity OAuth method alongside key/env.
    let (status, google_row) = call(app, Method::GET, "/api/integration/google", None).await;
    assert_eq!(status, StatusCode::OK, "{google_row:?}");
    let methods = google_row.unwrap()["data"]["methods"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        methods.iter().any(|m| {
            m.get("id").and_then(Value::as_str) == Some(ANTIGRAVITY_METHOD_ID)
                && m.get("type").and_then(Value::as_str) == Some("oauth")
        }),
        "google methods missing antigravity oauth: {methods:?}"
    );

    // 2. Start OAuth in manual code mode via HTTP form answer.
    let (status, start_body) = call(
        app,
        Method::POST,
        "/api/integration/google/connect/oauth",
        Some(json!({
            "methodID": ANTIGRAVITY_METHOD_ID,
            "label": "Work Account",
            "answer": { "noBrowser": true, "projectId": "explicit-proj" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{start_body:?}");
    let attempt = &start_body.unwrap()["data"];
    let attempt_id = attempt["attemptID"].as_str().unwrap().to_owned();
    assert_eq!(attempt["mode"], "code");
    assert!(
        attempt["url"]
            .as_str()
            .unwrap()
            .contains("accounts.google.com")
    );

    // Extract generated state from consent URL so completion passes CSRF state check.
    let consent_url = url::Url::parse(attempt["url"].as_str().unwrap()).unwrap();
    let oauth_state = consent_url
        .query_pairs()
        .find(|(k, _)| k == "state")
        .map(|(_, v)| v.into_owned())
        .unwrap();

    // 3. Poll shows pending before completion.
    let (status, poll_body) = call(
        app,
        Method::GET,
        &format!("/api/integration/google/connect/oauth/{attempt_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{poll_body:?}");
    assert_eq!(poll_body.unwrap()["data"]["status"], "pending");

    // 4. Complete OAuth with callback URL carrying code + state.
    let (status, complete_body) = call(
        app,
        Method::POST,
        &format!("/api/integration/google/connect/oauth/{attempt_id}/complete"),
        Some(json!({
            "code": format!("http://localhost:51121/oauth-callback?code=4/mock_auth_code&state={oauth_state}")
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{complete_body:?}");

    // Poll now reports complete.
    let (status, poll_done) = call(
        app,
        Method::GET,
        &format!("/api/integration/google/connect/oauth/{attempt_id}"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(poll_done.unwrap()["data"]["status"], "complete");

    verify_post_oauth_accounts_and_models(app).await;
}

async fn verify_post_oauth_accounts_and_models(app: &Router) {
    // 5. Account appears in /api/credential AND /api/antigravity/accounts.
    let (status, creds_body) = call(app, Method::GET, "/api/credential", None).await;
    assert_eq!(status, StatusCode::OK);
    let creds = creds_body.unwrap()["data"].as_array().unwrap().clone();
    assert_eq!(creds.len(), 1);
    assert_eq!(creds[0]["integrationID"], ANTIGRAVITY_PROVIDER_ID);

    let (status, accts_body) = call(app, Method::GET, "/api/antigravity/accounts", None).await;
    assert_eq!(status, StatusCode::OK, "{accts_body:?}");
    let accts_data = accts_body.unwrap();
    assert_eq!(accts_data["data"]["count"], 1);
    assert_eq!(
        accts_data["data"]["accounts"][0]["email"],
        "tester@example.com"
    );

    // 5b. OAuth completion auto-refreshes upstream models immediately so `/api/model`
    // includes both built-in Gemini 4 / Claude 5.5 models and newly discovered models.
    let (status, auto_models_body) = call(app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{auto_models_body:?}");
    let auto_models = auto_models_body.unwrap()["data"]
        .as_array()
        .unwrap()
        .clone();
    assert!(
        auto_models
            .iter()
            .any(|m| m["providerID"] == "google" && m["id"] == "antigravity-gemini-3.5-pro-ultra"),
        "expected OAuth completion to auto-refresh discovered models"
    );
    assert!(
        auto_models
            .iter()
            .any(|m| m["providerID"] == "google" && m["id"] == "antigravity-gemini-4-hydrogen"),
        "expected built-in Gemini 4 Hydrogen"
    );
    assert!(
        auto_models
            .iter()
            .any(|m| m["providerID"] == "google" && m["id"] == "antigravity-claude-opus-5-5"),
        "expected built-in Claude Opus 5.5"
    );
}

async fn verify_models_and_selection(app: &Router) -> String {
    // 6. Refresh quotas + models discovers `gemini-3.5-pro-ultra` dynamically in `/api/model`.
    let (status, refresh_body) =
        call(app, Method::POST, "/api/antigravity/models/refresh", None).await;
    assert_eq!(status, StatusCode::OK, "{refresh_body:?}");

    let (status, models_body) = call(app, Method::GET, "/api/model", None).await;
    assert_eq!(status, StatusCode::OK, "{models_body:?}");
    let models = models_body.unwrap()["data"].as_array().unwrap().clone();
    assert!(
        models
            .iter()
            .any(|m| m["providerID"] == "google" && m["id"] == "antigravity-gemini-3.5-pro-ultra"),
        "expected dynamically discovered model in /api/model"
    );

    // 7. Create a session and select newly discovered Antigravity model.
    let (status, ses_body) = call(
        app,
        Method::POST,
        "/api/session",
        Some(json!({ "title": "AG Test" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{ses_body:?}");
    let sid = ses_body.unwrap()["data"]["id"].as_str().unwrap().to_owned();
    let (status, model_select_body) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/model"),
        Some(json!({
            "model": { "providerID": "google", "id": "antigravity-gemini-3.5-pro-ultra" }
        })),
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{model_select_body:?}");
    sid
}

async fn verify_failover_streaming(harness: &TestHarness, app: &Router) {
    // 8. Add a second account so streaming tests 429 failover end-to-end.
    harness
        .service
        .upsert_exchange_result(
            AntigravityTokenExchange {
                refresh: "1//mock_refresh_2|proj-second".to_owned(),
                refresh_token: "1//mock_refresh_2".to_owned(),
                access: "[REDACTED_SECRET]".to_owned(),
                expires: 4_000_000_000_000,
                email: Some("backup@example.com".to_owned()),
                project_id: "proj-second".to_owned(),
                explicit_project_id: Some("proj-second".to_owned()),
                managed_project_id: None,
            },
            Some("Backup".to_owned()),
        )
        .await
        .unwrap();

    let (status, _) = call(
        app,
        Method::POST,
        "/api/antigravity/accounts/backup@example.com/disable",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, enabled_body) = call(
        app,
        Method::POST,
        "/api/antigravity/accounts/backup@example.com/enable",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(enabled_body.unwrap()["data"]["enabled"], true);

    let mut tmp_cat = Catalog::from_snapshot("{}").unwrap();
    overlay_catalog_models(&mut tmp_cat, None);
    let llm = LlmClient::new().unwrap();
    llm.set_hook(Some(Arc::clone(&harness.service) as _));
    let shared_llm = escape_llm::SharedLlmClient::new(llm.clone());
    assert!(
        shared_llm
            .resolve_model(&tmp_cat, "google/antigravity-gemini-3.5-pro-ultra")
            .is_ok(),
        "expected dynamic hook resolution on stale startup catalog"
    );
    let resolved = shared_llm
        .resolve_model(&tmp_cat, "google/antigravity-gemini-3.1-pro#low")
        .unwrap();
    let mut req = LlmRequest::new(resolved);
    req.messages = vec![LlmMessage::user("hello")];
    let mut stream = llm.stream(req).await.unwrap();
    let mut collected = String::new();
    while let Some(ev) = stream.next().await {
        if let LlmEvent::TextDelta { delta } = ev {
            collected.push_str(&delta);
        }
    }
    assert_eq!(collected, "Hello from Antigravity HTTP!");
    assert_eq!(harness.upstream.stream_hits.load(Ordering::SeqCst), 2);
}

async fn verify_google_search_and_cleanup(harness: &TestHarness, app: &Router, sid: String) {
    // 9. Execute `google_search` tool via AntigravityToolProvider.
    let dummy_session = SessionInfo {
        id: SessionId::from_wire(sid),
        parent_id: None,
        fork: None,
        project_id: ProjectId::from_wire("prj_test"),
        agent: None,
        model: None,
        cost: 0.0,
        tokens: Tokens::default(),
        outcome: None,
        time: SessionTimes {
            created: 1,
            updated: 1,
            busy: None,
            idle: None,
            viewed: None,
            archived: None,
        },
        title: Some("t".to_owned()),
        location: SessionLocation::new(harness.cfg_dir.path().to_string_lossy().into_owned()),
        subpath: None,
        metadata: None,
        permissions: None,
        revert: None,
    };
    let provider = AntigravityToolProvider::new(Arc::clone(&harness.service));
    let tools = provider.tools(&dummy_session, "build");
    assert_eq!(tools.len(), 1);
    assert_eq!(tools[0].name(), "google_search");

    let ctx = ToolContext {
        session_id: "ses_1".to_owned(),
        directory: harness.cfg_dir.path().to_path_buf(),
        cwd: harness.cfg_dir.path().to_path_buf(),
        cancel: None,
        whole_read: false,
    };
    let tool_res = tools[0]
        .execute(&ctx, json!({ "query": "rust edition 2024" }))
        .await
        .unwrap();
    let out = tool_res.output.unwrap_or_default();
    assert!(out.contains("Rust 1.85"), "{out}");
    assert!(out.contains("https://blog.rust-lang.org/"), "{out}");

    // 10. Deleting second account removes it cleanly; cancelling an unknown OAuth attempt is 204.
    let (status, _) = call(
        app,
        Method::DELETE,
        "/api/antigravity/accounts/backup@example.com",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, accts_after) = call(app, Method::GET, "/api/antigravity/accounts", None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(accts_after.unwrap()["data"]["count"], 1);

    let (status, _) = call(
        app,
        Method::DELETE,
        "/api/integration/google/connect/oauth/att_nonexistent",
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
}

#[tokio::test]
async fn antigravity_http_oauth_models_accounts_quotas_and_search_work_end_to_end() {
    let harness = setup_harness().await;
    let app = router(harness.state.clone());
    verify_oauth_connect_flow(&app).await;
    let sid = verify_models_and_selection(&app).await;
    verify_failover_streaming(&harness, &app).await;
    verify_google_search_and_cleanup(&harness, &app, sid).await;
}
