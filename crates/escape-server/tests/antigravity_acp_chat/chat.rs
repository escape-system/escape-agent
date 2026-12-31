use std::sync::Arc;

use axum::Router;
use axum::http::{Method, StatusCode};
use escape_antigravity::acp::{AntigravityAcpConfig, AntigravityAcpManager};
use escape_config::{ConfigService, LoadOptions};
use escape_llm::{Catalog, CatalogCell, LlmClient, SharedLlmClient};
use escape_runtime::{Runtime, RuntimeConfig};
use escape_server::data::antigravity_acp::AntigravityAcpTurnHook;
use escape_server::{AppState, BusSink, PermissionBroker, router};
use escape_store::Store;
use escape_tools::ToolRegistry;
use escape_types::{ServerInfo, ServerPaths};
use serde_json::json;

use crate::support::{RejectHttpModel, call, write_fake_chat_agy};

#[tokio::test]
async fn antigravity_acp_models_visibility_selection_and_chat_turn() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("repo");
    let bin = write_fake_chat_agy(tmp.path());

    let argv_log = tmp.path().join("acp-argv.jsonl");
    let mut cfg = AntigravityAcpConfig::new(tmp.path().join("state"));
    cfg.configured_binary = Some(bin);
    cfg.user_home = Some(tmp.path().to_path_buf());
    cfg.extra_env = vec![(
        "FAKE_ACP_ARGV_LOG".to_owned(),
        argv_log.display().to_string(),
    )];
    let acp = Arc::new(AntigravityAcpManager::new(cfg));

    let store = Arc::new(
        Store::open(&tmp.path().join("db.sqlite"))
            .await
            .expect("db"),
    );
    let config = Arc::new(
        ConfigService::load(
            LoadOptions::new(&repo)
                .with_env(
                    "ESCAPE_CONFIG",
                    repo.join("missing.json").display().to_string(),
                )
                .with_env("ESCAPE_CONFIG_CONTENT", "{}"),
        )
        .expect("config"),
    );
    let mut catalog = Catalog::from_snapshot("{}").expect("empty catalog");
    acp.overlay_catalog(&mut catalog);
    let catalog = Arc::new(catalog);
    let catalog_cell = Arc::new(CatalogCell::from_arc(Arc::clone(&catalog)));

    let info = ServerInfo {
        version: "test".to_owned(),
        pid: 1,
        hostname: None,
        urls: vec![],
        paths: ServerPaths {
            tmp: tmp.path().display().to_string(),
        },
        capabilities: None,
    };
    let base_state = AppState::new(info, None, repo.clone())
        .with_store(Arc::clone(&store))
        .with_config(Arc::clone(&config))
        .with_catalog(Arc::clone(&catalog))
        .with_antigravity_acp(Arc::clone(&acp));

    let broker = Arc::new(PermissionBroker::from_state(&base_state));
    let sink = Arc::new(BusSink::from_state(&base_state));
    let runtime = Arc::new(
        Runtime::new_with_model_client(
            RuntimeConfig {
                store: Arc::clone(&store),
                config: Arc::clone(&config),
                catalog: catalog_cell,
                client: Arc::new(SharedLlmClient::new(LlmClient::new().expect("client"))),
                tools: Arc::new(ToolRegistry::with_defaults()),
                sink,
                permissions: broker.clone(),
            },
            Arc::new(RejectHttpModel),
        )
        .with_harness_turn(Arc::new(AntigravityAcpTurnHook::new(Arc::clone(&acp)))),
    );
    runtime.start().await.expect("runtime start");
    let app = router(
        base_state
            .with_runtime(Arc::clone(&runtime))
            .with_permissions(broker),
    );

    verify_visibility_and_registry(&app, &acp).await;
    verify_chat_turn_delegation(&app).await;
    verify_integration_and_quotas(&app).await;
    verify_custom_agent_launch(&argv_log, &acp);
    acp.shutdown().await;
}

fn verify_custom_agent_launch(argv_log: &std::path::Path, acp: &AntigravityAcpManager) {
    let text = std::fs::read_to_string(argv_log).expect("read fake agy argv log");
    let argvs: Vec<Vec<String>> = text
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|value| value.get("event").and_then(|v| v.as_str()) == Some("argv"))
        .filter_map(|value| value.get("argv").and_then(|v| v.as_array()).cloned())
        .map(|argv| {
            argv.into_iter()
                .filter_map(|arg| arg.as_str().map(str::to_owned))
                .collect::<Vec<_>>()
        })
        .filter(|argv| argv.iter().any(|arg| arg == "acp"))
        .collect();
    assert_eq!(
        argvs.len(),
        1,
        "expected one persistent agy acp launch: {argvs:?}"
    );
    assert!(
        argvs[0]
            .windows(2)
            .any(|pair| pair == ["--agent", "escape-agent-harness"]),
        "expected --agent escape-agent-harness in argv: {:?}",
        argvs[0]
    );
    let profile = acp.profile();
    let agent_path = profile.custom_agent_path();
    assert!(
        agent_path.ends_with("config/agents/escape-agent-harness.md"),
        "{}",
        agent_path.display()
    );
    let agent_md = std::fs::read_to_string(&agent_path).expect("generated custom agent markdown");
    assert!(
        agent_md.contains("excludeDefaultComponents: true"),
        "{agent_md}"
    );
    assert!(agent_md.contains("inheritMcp: true"), "{agent_md}");
    assert!(
        agent_md.contains("\n# Escape Agent Harness\n"),
        "{agent_md}"
    );
}

async fn verify_visibility_and_registry(app: &Router, acp: &AntigravityAcpManager) {
    // 1. Signed-out: antigravity-acp must not appear in connected /api/provider or /api/model.
    let (st, provs) = call(app, Method::GET, "/api/provider", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !provs["data"]
            .as_array()
            .expect("array")
            .iter()
            .any(|p| p["id"] == "antigravity-acp")
    );
    let (st, mods) = call(app, Method::GET, "/api/model", None).await;
    assert_eq!(st, StatusCode::OK);
    assert!(
        !mods["data"]
            .as_array()
            .expect("array")
            .iter()
            .any(|m| m["id"] == "gemini-4-hydrogen")
    );

    // 2. Signed-in: gemini-4-hydrogen appears cleanly in /api/provider, /api/model, /api/models/registry.
    std::fs::create_dir_all(&acp.profile().acp_dir).expect("acp dir");
    std::fs::write(&acp.profile().token_path, "{}").expect("token");

    let (st, provs) = call(app, Method::GET, "/api/provider", None).await;
    assert_eq!(st, StatusCode::OK);
    let acp_prov = provs["data"]
        .as_array()
        .expect("array")
        .iter()
        .find(|p| p["id"] == "antigravity-acp")
        .expect("antigravity-acp provider connected");
    assert_eq!(acp_prov["canonical"], "google");

    let (st, mods) = call(app, Method::GET, "/api/model", None).await;
    assert_eq!(st, StatusCode::OK);
    let hydrogen = mods["data"]
        .as_array()
        .expect("array")
        .iter()
        .find(|m| m["providerID"] == "antigravity-acp" && m["id"] == "gemini-4-hydrogen")
        .expect("gemini-4-hydrogen exposed when signed in");
    assert_eq!(hydrogen["name"], "Gemini 4 Hydrogen");

    // 3. models.hidden toggle works via PUT /api/config/models.
    let (st, reg_put) = call(
        app,
        Method::PUT,
        "/api/config/models",
        Some(json!({ "hidden": ["antigravity-acp/gemini-4-hydrogen"] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{reg_put:?}");
    let hidden_entry = reg_put["data"]["models"]
        .as_array()
        .expect("models")
        .iter()
        .find(|m| m["providerID"] == "antigravity-acp" && m["id"] == "gemini-4-hydrogen")
        .expect("registry entry");
    assert_eq!(hidden_entry["visible"], false);

    let (st, _) = call(
        app,
        Method::PUT,
        "/api/config/models",
        Some(json!({ "hidden": [] })),
    )
    .await;
    assert_eq!(st, StatusCode::OK);
}

async fn verify_chat_turn_delegation(app: &Router) {
    // 4. Create Chat session, select antigravity-acp/gemini-4-hydrogen#xhigh, send prompt & wait.
    let (st, ses) = call(app, Method::POST, "/api/session", Some(json!({}))).await;
    assert_eq!(st, StatusCode::OK, "{ses:?}");
    let sid = ses["data"]["id"].as_str().expect("sid").to_owned();

    let (st, sel) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/model"),
        Some(json!({
            "model": {
                "providerID": "antigravity-acp",
                "id": "gemini-4-hydrogen",
                "variant": "xhigh"
            }
        })),
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{sel:?}");

    let (st, pr) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Inspect Cargo workspace with Hydrogen" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pr:?}");

    let (st, w) = call(
        app,
        Method::POST,
        &format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{w:?}");

    let (st, msgs) = call(
        app,
        Method::GET,
        &format!("/api/session/{sid}/message?order=asc"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{msgs:?}");
    let assistant = msgs["data"]
        .as_array()
        .expect("messages")
        .iter()
        .find(|m| m["type"] == "assistant")
        .expect("assistant message");
    let content = assistant["content"].as_array().expect("parts");
    assert!(
        content
            .iter()
            .any(|p| p["type"] == "reasoning" && p["text"] == "Thinking deeply... "),
        "missing reasoning part: {content:?}"
    );
    let read_tool = content
        .iter()
        .find(|p| p["type"] == "tool" && p["id"] == "tc_read_1")
        .unwrap_or_else(|| panic!("missing tool part: {content:?}"));
    assert_eq!(
        read_tool["native"]["source"], "acp",
        "native ACP tool calls must be marked as acp: {read_tool:?}"
    );
    assert!(
        content
            .iter()
            .any(|p| p["type"] == "text" && p["text"] == "Hydrogen reply (gemini-4-hydrogen-xhigh)"),
        "missing selected-model reply: {content:?}"
    );

    let (st, updated_ses) = call(app, Method::GET, &format!("/api/session/{sid}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        updated_ses["data"]["metadata"]["acpSessionID"],
        "sess_chat_1"
    );
    let sig1 = updated_ses["data"]["metadata"]["acpPolicySignature"]
        .as_str()
        .expect("acpPolicySignature recorded");
    assert!(
        sig1.contains("agent=engineer") && sig1.contains("complex=false"),
        "unexpected initial acpPolicySignature: {sig1}"
    );
    assert_eq!(
        updated_ses["data"]["title"],
        "Inspect Cargo workspace with Hydrogen"
    );
    verify_policy_signature_reset(app, &sid).await;
}

async fn verify_policy_signature_reset(app: &Router, sid: &str) {
    // Changing SessionFlags (complex level 2) updates acpPolicySignature and opens a fresh ACP session.
    let (st, fl) = call(
        app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 2 } })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{fl:?}");

    let (st, pr2) = call(
        app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "Coordinate under complex level 2" })),
    )
    .await;
    assert_eq!(st, StatusCode::OK, "{pr2:?}");
    let (st, w2) = call(
        app,
        Method::POST,
        &format!("/api/experimental/session/{sid}/wait?timeout=10"),
        None,
    )
    .await;
    assert_eq!(st, StatusCode::NO_CONTENT, "{w2:?}");

    let (st, updated_ses2) = call(app, Method::GET, &format!("/api/session/{sid}"), None).await;
    assert_eq!(st, StatusCode::OK);
    assert_eq!(
        updated_ses2["data"]["metadata"]["acpSessionID"],
        "sess_chat_2"
    );
    let sig2 = updated_ses2["data"]["metadata"]["acpPolicySignature"]
        .as_str()
        .expect("updated acpPolicySignature recorded");
    assert!(
        sig2.contains("complex=true:2") && sig2.contains("restrict=true"),
        "unexpected complex acpPolicySignature: {sig2}"
    );
}

async fn verify_integration_and_quotas(app: &Router) {
    // 5. Verify `/api/integration` keeps ACP metadata (`tosSafe`, `controlPlaneRoute`, OAuth + key methods)
    //    and `/api/quotas` does not duplicate `"antigravity-acp"`.
    let (st, ints) = call(app, Method::GET, "/api/integration", None).await;
    assert_eq!(st, StatusCode::OK, "{ints:?}");
    let acp_int = ints["data"]
        .as_array()
        .expect("integration list")
        .iter()
        .find(|row| row["id"] == "antigravity-acp")
        .expect("antigravity-acp integration present");
    assert_eq!(acp_int["metadata"]["tosSafe"], true);
    assert_eq!(
        acp_int["metadata"]["controlPlaneRoute"],
        "/api/antigravity/acp"
    );
    assert!(
        acp_int["methods"]
            .as_array()
            .expect("methods")
            .iter()
            .any(|m| m["type"] == "oauth"),
        "ACP oauth method must not be shadowed: {acp_int:?}"
    );

    let (st, quotas) = call(app, Method::GET, "/api/quotas", None).await;
    assert_eq!(st, StatusCode::OK, "{quotas:?}");
    let acp_quota_count = quotas["data"]["providers"]
        .as_array()
        .expect("quotas providers")
        .iter()
        .filter(|entry| entry["providerID"] == "antigravity-acp")
        .count();
    assert_eq!(
        acp_quota_count, 1,
        "antigravity-acp must appear once in /api/quotas"
    );
}
