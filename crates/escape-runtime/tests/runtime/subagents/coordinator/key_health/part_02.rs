
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn quota_reserve_and_request_limits_match_spawn_denial_in_key_health() {
    let harness = Harness::new(
        vec![
            named_tool_script("key_health", "call_kh", json!({"include_models": true})),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "models": {
                "quota": {
                    "reserve_percent": 20,
                    "window_hours": 5,
                    "models": {
                        "test/alpha": { "max_cost_usd": 5.0 },
                        "test/beta": { "max_requests": 5 }
                    }
                }
            }
        }),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;
    let now = escape_types::now_millis();
    harness
        .store
        .append_message(escape_store::NewMessage {
            id: "msg_seed_alpha".to_owned(),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": { "providerID": "test", "id": "alpha" },
                "cost": 4.0,
                "tokens": { "input": 10, "output": 5, "reasoning": 0 },
            }),
            time_created: now,
        })
        .await
        .expect("seed alpha cost");
    for i in 0..4 {
        harness
            .store
            .append_message(escape_store::NewMessage {
                id: format!("msg_seed_beta_{i}"),
                session_id: harness.session.clone(),
                kind: "assistant".to_owned(),
                data: json!({
                    "model": { "providerID": "test", "id": "beta" },
                    "cost": 0.0,
                    "tokens": { "input": 1, "output": 1, "reasoning": 0 },
                }),
                time_created: now,
            })
            .await
            .expect("seed beta req");
    }

    harness.prompt("inspect").await;
    let kh: Value =
        serde_json::from_str(&request_tool_result(&harness.model.requests()[1], 0)).expect("json");
    let test_models = kh["providers"]
        .as_array()
        .expect("providers")
        .iter()
        .find(|p| p["providerID"] == "test")
        .expect("test")["models"]
        .as_array()
        .expect("models");
    let alpha = test_models
        .iter()
        .find(|m| m["ref"] == "test/alpha")
        .unwrap();
    assert_eq!(alpha["quota"]["remainingPercent"], json!(0.0));
    assert_eq!(alpha["quota"]["reservePercent"], json!(20));
    assert_eq!(alpha["quota"]["limited"], json!(true));
    assert!(alpha["quota"].get("remainingRequests").is_none());

    let beta = test_models
        .iter()
        .find(|m| m["ref"] == "test/beta")
        .unwrap();
    assert_eq!(beta["quota"]["remainingPercent"], json!(0.0));
    assert_eq!(beta["quota"]["remainingRequests"], json!(0));
    assert_eq!(beta["quota"]["reservePercent"], json!(20));
    assert_eq!(beta["quota"]["limited"], json!(true));

    let spawn = subagent_tool(&harness, "subagent");
    let ctx = tool_context(&harness, &harness.session);
    let alpha_err = spawn
        .execute(
            &ctx,
            json!({"agent": "general", "description": "over cost", "prompt": "hi", "model": "test/alpha"}),
        )
        .await
        .expect_err("alpha exhausted by reserve");
    assert!(
        alpha_err.to_string().contains("quota_cost 4.00/4.00"),
        "{alpha_err}"
    );
    let beta_err = spawn
        .execute(
            &ctx,
            json!({"agent": "general", "description": "over reqs", "prompt": "hi", "model": "test/beta"}),
        )
        .await
        .expect_err("beta exhausted by reserve");
    assert!(
        beta_err.to_string().contains("quota_requests 4/5"),
        "{beta_err}"
    );
}

#[tokio::test]
async fn provider_filter_keeps_global_agent_models_and_rotates_past_cooling_active_key() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "key_health",
                "call_kh",
                json!({"provider": "other", "include_models": true}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({
            "agents": { "organizer": { "model": "test/beta" } },
            "models": { "chain": ["test/beta"] }
        }),
        None,
    )
    .await;
    seed_curated_catalog_and_creds(&harness).await;
    harness
        .store
        .create_credential(escape_store::NewCredential {
            id: Some("cred_test_backup".to_owned()),
            integration_id: "test".to_owned(),
            label: Some("Backup".to_owned()),
            value: json!({"type": "key", "key": "sk-backup"}),
            active: Some(false),
        })
        .await
        .expect("backup cred");
    harness.runtime.key_pool().mark(
        "test",
        Some("cred_test"),
        escape_llm::FailureKind::RateLimit,
        escape_types::now_millis(),
    );

    harness.prompt("inspect other").await;
    let kh: Value =
        serde_json::from_str(&request_tool_result(&harness.model.requests()[1], 0)).expect("json");
    let providers = kh["providers"].as_array().expect("providers");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["providerID"], "other");
    assert_eq!(kh["agentModels"]["organizer"], "test/beta");
    assert_eq!(kh["chain"], json!(["test/beta"]));
    assert_eq!(
        kh["agentSelections"]["organizer"]["credentialID"], "cred_test_backup",
        "cooling active key must resolve display selection to healthy backup: {kh}"
    );
}
