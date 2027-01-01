
#[tokio::test]
async fn quota_allowlist_and_session_selections_omit_unset_fields() {
    let result = with_key_health_source(
        Some(Arc::new(RichReportSource)),
        KeyHealthTool.execute(&ctx(), json!({"include_models": true})),
    )
    .await
    .expect("rich report");
    let raw = result.output.expect("compact json");
    assert!(
        !raw.contains(":null"),
        "optional fields must be omitted, never null: {raw}"
    );
    let payload = result.metadata.expect("metadata");
    let alpha = &payload["providers"][0]["models"][0];
    assert_eq!(alpha["quota"]["remainingPercent"], json!(0.0));
    assert_eq!(alpha["quota"]["remainingRequests"], json!(0));
    assert_eq!(alpha["quota"]["reservePercent"], json!(20));
    assert_eq!(alpha["quota"]["limited"], json!(true));
    assert_eq!(alpha["allowedAgents"], json!(["foreman"]));

    let beta = &payload["providers"][0]["models"][1];
    assert!(beta["quota"].get("remainingRequests").is_none());
    assert!(beta["quota"].get("reservePercent").is_none());
    assert!(beta.get("allowedAgents").is_none());

    let sessions = payload["sessionSelections"]
        .as_array()
        .expect("sessionSelections");
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["sessionID"], json!("ses_org_1"));
    assert_eq!(sessions[0]["agent"], json!("organizer"));
    assert_eq!(sessions[0]["title"], json!("Class A"));
    assert_eq!(sessions[0]["peerID"], json!("ses_root"));
    assert!(sessions[0].get("coordinatorID").is_none());
    assert!(sessions[0].get("credentialSource").is_none());
}

#[derive(Debug)]
struct QueryAwareSource {
    seen: std::sync::Mutex<Option<KeyHealthQuery>>,
}

impl QueryAwareSource {
    fn new() -> Self {
        Self {
            seen: std::sync::Mutex::new(None),
        }
    }
}

#[async_trait]
impl KeyHealthSource for QueryAwareSource {
    async fn providers(
        &self,
        provider: Option<&str>,
        _now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String> {
        let all = vec![
            KeyHealthProvider {
                provider_id: "fireworks".to_owned(),
                keys: vec![healthy("cred_fw", "FW Main", true)],
            },
            KeyHealthProvider {
                provider_id: "opencode-go".to_owned(),
                keys: vec![healthy("cred_oc", "OC Main", true)],
            },
        ];
        Ok(all
            .into_iter()
            .filter(|entry| provider.is_none_or(|id| id == entry.provider_id))
            .collect())
    }

    async fn report_for_session_with_query(
        &self,
        session_id: Option<&str>,
        query: &KeyHealthQuery,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        *self
            .seen
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(query.clone());
        let providers = self.providers(query.provider.as_deref(), now_ms).await?;
        let mut provider_models = BTreeMap::new();
        let mut provider_model_stats = BTreeMap::new();
        if query.include_models {
            provider_models.insert(
                "fireworks".to_owned(),
                vec![KeyHealthModel {
                    model_id: "deepseek-v3".to_owned(),
                    reference: "fireworks/deepseek-v3".to_owned(),
                    name: "DeepSeek V3".to_owned(),
                    tools: true,
                    favorite: true,
                    ..KeyHealthModel::default()
                }],
            );
            provider_model_stats.insert(
                "fireworks".to_owned(),
                KeyHealthProviderModelStats {
                    total_models: 42,
                    truncated: true,
                },
            );
            provider_model_stats.insert(
                "opencode-go".to_owned(),
                KeyHealthProviderModelStats {
                    total_models: 2,
                    truncated: false,
                },
            );
        }
        let mut agents = BTreeMap::new();
        agents.insert("explore".to_owned(), "opencode-go/fast-2".to_owned());
        Ok(KeyHealthReport {
            providers,
            provider_models,
            provider_model_stats,
            current_session: Some(KeyHealthCurrentSession {
                session_id: session_id.unwrap_or("ses_unknown").to_owned(),
                agent: "engineer".to_owned(),
                model: Some("fireworks/deepseek-v3".to_owned()),
                credential_id: Some("cred_fw".to_owned()),
                credential_label: Some("FW Main".to_owned()),
                credential_source: None,
            }),
            subagent_model_overrides: Some(KeyHealthSubagentModelOverrides {
                default_model: Some("opencode-go/fast-1".to_owned()),
                key: None,
                agents,
            }),
            ..KeyHealthReport::default()
        })
    }
}

#[tokio::test]
async fn blank_provider_treated_as_none_and_query_implies_include_models_with_rich_fields() {
    let source = Arc::new(QueryAwareSource::new());
    // Grammar-LLM style payload: empty provider, query present, include_models=false, curated_only=true.
    let result = with_key_health_source(
        Some(Arc::clone(&source) as Arc<dyn KeyHealthSource>),
        KeyHealthTool.execute(
            &ctx(),
            json!({
                "provider": "   ",
                "query": "deepseek",
                "include_models": false,
                "curated_only": true
            }),
        ),
    )
    .await
    .expect("query-aware execution succeeds");

    let seen = source.seen.lock().unwrap().clone().expect("query recorded");
    assert_eq!(seen.provider, None);
    assert_eq!(seen.query.as_deref(), Some("deepseek"));
    assert!(seen.include_models, "query must imply include_models=true");
    assert!(seen.curated_only);

    let raw = result.output.expect("compact json");
    assert!(
        !raw.contains(":null"),
        "optional fields must be omitted, never null: {raw}"
    );
    let payload = result.metadata.expect("metadata");
    assert_eq!(payload["providers"].as_array().unwrap().len(), 2);

    // Fireworks provider has truncated stats -> totalModels & truncated emitted.
    let fw = &payload["providers"][0];
    assert_eq!(fw["providerID"], json!("fireworks"));
    assert_eq!(fw["totalModels"], json!(42));
    assert_eq!(fw["truncated"], json!(true));
    assert_eq!(fw["models"][0]["ref"], json!("fireworks/deepseek-v3"));

    // opencode-go provider has truncated=false -> totalModels & truncated omitted.
    let oc = &payload["providers"][1];
    assert_eq!(oc["providerID"], json!("opencode-go"));
    assert!(oc.get("totalModels").is_none());
    assert!(oc.get("truncated").is_none());

    // currentSession omits None credentialSource.
    let cs = &payload["currentSession"];
    assert_eq!(cs["sessionID"], json!("ses_test"));
    assert_eq!(cs["agent"], json!("engineer"));
    assert_eq!(cs["model"], json!("fireworks/deepseek-v3"));
    assert_eq!(cs["credentialID"], json!("cred_fw"));
    assert_eq!(cs["credentialLabel"], json!("FW Main"));
    assert!(cs.get("credentialSource").is_none());

    // subagentModelOverrides omits None key and includes defaultModel + agents.
    let overrides = &payload["subagentModelOverrides"];
    assert_eq!(overrides["defaultModel"], json!("opencode-go/fast-1"));
    assert!(overrides.get("key").is_none());
    assert_eq!(overrides["agents"]["explore"], json!("opencode-go/fast-2"));

    // Empty provider & empty query with include_models=false treats both as None.
    let source2 = Arc::new(QueryAwareSource::new());
    let empty_all = with_key_health_source(
        Some(Arc::clone(&source2) as Arc<dyn KeyHealthSource>),
        KeyHealthTool.execute(
            &ctx(),
            json!({
                "provider": "",
                "query": "",
                "include_models": false,
                "curated_only": false
            }),
        ),
    )
    .await
    .expect("all-empty optional args succeed");
    let seen2 = source2.seen.lock().unwrap().clone().unwrap();
    assert_eq!(seen2.provider, None);
    assert_eq!(seen2.query, None);
    assert!(!seen2.include_models);
    assert!(!seen2.curated_only);
    let meta2 = empty_all.metadata.expect("metadata");
    assert_eq!(meta2["providers"].as_array().unwrap().len(), 2);
    assert!(meta2["providers"][0].get("models").is_none());
    assert!(meta2["providers"][0].get("truncated").is_none());
    assert!(meta2.get("currentSession").is_some());
}

#[test]
fn empty_subagent_model_overrides_is_omitted() {
    assert!(subagent_model_overrides_json(&KeyHealthSubagentModelOverrides::default()).is_none());
    assert!(
        subagent_model_overrides_json(&KeyHealthSubagentModelOverrides {
            default_model: Some("   ".to_owned()),
            key: Some(String::new()),
            agents: BTreeMap::new(),
        })
        .is_none()
    );
}
