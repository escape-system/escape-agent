use std::path::PathBuf;

use super::*;

#[derive(Debug)]
struct FakeSource {
    providers: Vec<KeyHealthProvider>,
}

#[async_trait]
impl KeyHealthSource for FakeSource {
    async fn providers(
        &self,
        provider: Option<&str>,
        _now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String> {
        Ok(self
            .providers
            .iter()
            .filter(|entry| match provider {
                Some(id) => id == entry.provider_id,
                None => true,
            })
            .cloned()
            .collect())
    }
}

fn ctx() -> ToolContext {
    ToolContext {
        session_id: "ses_test".to_owned(),
        directory: PathBuf::from("/tmp"),
        cwd: PathBuf::from("/tmp"),
        cancel: None,
        whole_read: false,
    }
}

fn healthy(credential_id: &str, label: &str, active: bool) -> KeyHealthKey {
    KeyHealthKey {
        credential_id: Some(credential_id.to_owned()),
        label: Some(label.to_owned()),
        active,
        ..KeyHealthKey::default()
    }
}

fn cooling(credential_id: &str) -> KeyHealthKey {
    KeyHealthKey {
        limited: true,
        cooldown_until_ms: Some(1_794_709_019_047),
        kind: Some("quota".to_owned()),
        failures: Some(2),
        ..healthy(credential_id, "Backup", false)
    }
}

fn env_key() -> KeyHealthKey {
    KeyHealthKey {
        source: Some("env".to_owned()),
        ..KeyHealthKey::default()
    }
}

async fn run(providers: Vec<KeyHealthProvider>, input: Value) -> Value {
    let result = with_key_health_source(
        Some(Arc::new(FakeSource { providers })),
        KeyHealthTool.execute(&ctx(), input),
    )
    .await
    .expect("tool result");
    result.metadata.expect("metadata")
}

fn field_names(key: &Value) -> Vec<String> {
    let mut names: Vec<String> = key
        .as_object()
        .expect("key object")
        .keys()
        .cloned()
        .collect();
    names.sort_unstable();
    names
}

#[tokio::test]
async fn a_healthy_key_carries_no_cooldown_fields() {
    let payload = run(
        vec![KeyHealthProvider {
            provider_id: "opencode-go".to_owned(),
            keys: vec![healthy("cred_a", "OpenCode Go", true), env_key()],
        }],
        json!({}),
    )
    .await;
    let keys = payload["providers"][0]["keys"].as_array().expect("keys");
    assert_eq!(
        field_names(&keys[0]),
        vec!["active", "credentialID", "label", "limited"]
    );
    assert_eq!(keys[0]["limited"], json!(false));
    assert_eq!(
        field_names(&keys[1]),
        vec!["active", "limited", "source"],
        "the environment key has no credentialID"
    );
    assert_eq!(keys[1]["source"], json!("env"));
    let summary = payload["summary"].as_str().expect("summary");
    assert!(summary.contains("all healthy"), "{summary}");
    assert!(summary.contains("2 keys for opencode-go"), "{summary}");
}

#[tokio::test]
async fn a_cooling_key_reports_its_deadline_and_class() {
    let payload = run(
        vec![KeyHealthProvider {
            provider_id: "opencode-go".to_owned(),
            keys: vec![healthy("cred_a", "OpenCode Go", true), cooling("cred_b")],
        }],
        json!({}),
    )
    .await;
    let keys = payload["providers"][0]["keys"].as_array().expect("keys");
    assert_eq!(
        field_names(&keys[1]),
        vec![
            "active",
            "cooldownUntilMs",
            "credentialID",
            "failures",
            "kind",
            "label",
            "limited"
        ]
    );
    assert_eq!(keys[1]["cooldownUntilMs"], json!(1_794_709_019_047_i64));
    assert_eq!(keys[1]["kind"], json!("quota"));
    assert_eq!(keys[1]["failures"], json!(2));
    let summary = payload["summary"].as_str().expect("summary");
    assert!(summary.contains("1 usable key"), "{summary}");
    assert!(summary.contains("cooling down (quota) until"), "{summary}");
}

#[tokio::test]
async fn the_provider_filter_selects_exactly_one_provider() {
    let payload = run(
        vec![
            KeyHealthProvider {
                provider_id: "opencode-go".to_owned(),
                keys: vec![healthy("cred_a", "OpenCode Go", true)],
            },
            KeyHealthProvider {
                provider_id: "anthropic".to_owned(),
                keys: vec![healthy("cred_x", "Anthropic", true)],
            },
        ],
        json!({"provider": "anthropic"}),
    )
    .await;
    let providers = payload["providers"].as_array().expect("providers");
    assert_eq!(providers.len(), 1);
    assert_eq!(providers[0]["providerID"], json!("anthropic"));

    let filtered = run(
        vec![KeyHealthProvider {
            provider_id: "opencode-go".to_owned(),
            keys: vec![healthy("cred_a", "OpenCode Go", true)],
        }],
        json!({"provider": "opencode-go"}),
    )
    .await;
    assert_eq!(
        filtered["providers"].as_array().expect("providers").len(),
        1
    );
}

#[tokio::test]
async fn an_unknown_provider_reports_an_empty_layout_not_an_error() {
    let payload = run(Vec::new(), json!({"provider": "nope"})).await;
    assert_eq!(payload["providers"], json!([]));
    let summary = payload["summary"].as_str().expect("summary");
    assert!(summary.contains("no stored keys"), "{summary}");
}

#[tokio::test]
async fn without_a_source_the_tool_reports_a_typed_error() {
    let error = KeyHealthTool
        .execute(&ctx(), json!({}))
        .await
        .expect_err("no source is bound");
    assert!(error.to_string().contains("key pool"), "{error}");
}

#[tokio::test]
async fn the_result_exposes_only_the_documented_fields() {
    // Structural no-leak proof: the serialized key object is an allowlist,
    // so a secret has no field that could carry it.
    let payload = run(
        vec![KeyHealthProvider {
            provider_id: "opencode-go".to_owned(),
            keys: vec![cooling("cred_b"), env_key()],
        }],
        json!({}),
    )
    .await;
    let text = payload.to_string();
    for forbidden in ["key\"", "secret", "apiKey", "access", "token"] {
        assert!(
            !text.contains(forbidden),
            "`{forbidden}` must not appear in the result: {text}"
        );
    }
}

#[derive(Debug)]
struct TestModelSource;

#[async_trait]
impl KeyHealthSource for TestModelSource {
    async fn providers(
        &self,
        _provider: Option<&str>,
        _now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String> {
        Ok(vec![KeyHealthProvider {
            provider_id: "opencode-go".to_owned(),
            keys: vec![healthy("cred_a", "OpenCode Go", true)],
        }])
    }

    async fn report(
        &self,
        provider: Option<&str>,
        include_models: bool,
        now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let providers = self.providers(provider, now_ms).await?;
        if !include_models {
            return Ok(KeyHealthReport {
                providers,
                ..KeyHealthReport::default()
            });
        }
        let mut provider_models = BTreeMap::new();
        provider_models.insert(
            "opencode-go".to_owned(),
            vec![
                KeyHealthModel {
                    model_id: "fast-1".to_owned(),
                    reference: "opencode-go/fast-1".to_owned(),
                    name: "Fast 1".to_owned(),
                    context_limit: Some(128_000),
                    output_limit: Some(16_384),
                    tools: true,
                    favorite: true,
                    note: Some("fast coding default".to_owned()),
                    ..KeyHealthModel::default()
                },
                KeyHealthModel {
                    model_id: "fast-2".to_owned(),
                    reference: "opencode-go/fast-2".to_owned(),
                    name: "Fast 2".to_owned(),
                    context_limit: Some(128_000),
                    output_limit: Some(16_384),
                    tools: true,
                    ..KeyHealthModel::default()
                },
            ],
        );
        let mut agent_models = BTreeMap::new();
        agent_models.insert("organizer".to_owned(), "opencode-go/fast-1".to_owned());
        let mut chains = BTreeMap::new();
        chains.insert("explore".to_owned(), vec!["opencode-go/fast-2".to_owned()]);
        Ok(KeyHealthReport {
            providers,
            provider_models,
            agent_models,
            chain: vec!["opencode-go/fast-1".to_owned()],
            chains,
            favorites: vec!["opencode-go/fast-1".to_owned()],
            ..KeyHealthReport::default()
        })
    }
}

#[derive(Debug)]
struct SelectionSource;

#[async_trait]
impl KeyHealthSource for SelectionSource {
    async fn providers(
        &self,
        _provider: Option<&str>,
        _now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String> {
        Ok(vec![KeyHealthProvider {
            provider_id: "test".to_owned(),
            keys: vec![healthy("cred_active", "Active key", true)],
        }])
    }

    async fn report_for_session(
        &self,
        session_id: Option<&str>,
        _provider: Option<&str>,
        include_models: bool,
        _now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let mut report = KeyHealthReport {
            providers: self.providers(None, 0).await?,
            ..KeyHealthReport::default()
        };
        if include_models {
            report.agent_selections.insert(
                "organizer".to_owned(),
                KeyHealthSelection {
                    session_id: session_id.map(str::to_owned),
                    model: "test/beta".to_owned(),
                    credential_id: Some("cred_active".to_owned()),
                    credential_label: Some("Active key".to_owned()),
                    credential_source: None,
                },
            );
        }
        Ok(report)
    }
}

#[tokio::test]
async fn include_models_reports_agent_selections_without_key_material() {
    let result = with_key_health_source(
        Some(Arc::new(SelectionSource)),
        KeyHealthTool.execute(&ctx(), json!({"include_models": true})),
    )
    .await
    .expect("selection report");
    let payload = result.metadata.expect("metadata");
    let organizer = &payload["agentSelections"]["organizer"];
    assert_eq!(organizer["model"], json!("test/beta"));
    assert_eq!(organizer["sessionID"], json!("ses_test"));
    assert_eq!(organizer["credentialID"], json!("cred_active"));
    assert_eq!(organizer["credentialLabel"], json!("Active key"));
    assert!(!result.output.unwrap_or_default().contains("sk-"));
}

#[tokio::test]
async fn include_models_surfaces_models_and_agent_defaults_only_when_requested() {
    let without = with_key_health_source(
        Some(Arc::new(TestModelSource)),
        KeyHealthTool.execute(&ctx(), json!({})),
    )
    .await
    .expect("default")
    .metadata
    .expect("metadata");
    assert!(without["providers"][0].get("models").is_none());
    assert!(without.get("agentModels").is_none());
    assert!(without.get("chain").is_none());
    assert!(without.get("favorites").is_none());

    let with_res = with_key_health_source(
        Some(Arc::new(TestModelSource)),
        KeyHealthTool.execute(&ctx(), json!({"include_models": true})),
    )
    .await
    .expect("with models");
    let compact = with_res.output.expect("compact text");
    assert!(
        !compact.contains('\n'),
        "key_health output uses compact single-line JSON: {compact}"
    );
    let with = with_res.metadata.expect("metadata");
    assert_eq!(
        with["providers"][0]["models"][0]["ref"],
        json!("opencode-go/fast-1")
    );
    assert_eq!(with["providers"][0]["models"][0]["favorite"], json!(true));
    assert_eq!(
        with["providers"][0]["models"][0]["note"],
        json!("fast coding default")
    );
    assert!(with["providers"][0]["models"][1].get("favorite").is_none());
    assert!(with["providers"][0]["models"][1].get("note").is_none());
    assert_eq!(
        with["agentModels"]["organizer"],
        json!("opencode-go/fast-1")
    );
    assert_eq!(with["chain"], json!(["opencode-go/fast-1"]));
    assert_eq!(with["chains"]["explore"], json!(["opencode-go/fast-2"]));
    assert_eq!(with["favorites"], json!(["opencode-go/fast-1"]));
}

#[test]
fn multi_day_cooldown_formats_calendar_date() {
    // 2030-05-15 14:30:00 UTC in epoch milliseconds.
    let ms = 1_905_085_800_000_i64;
    let formatted = super::clock(ms);
    assert_eq!(formatted, "2030-05-15 14:30 UTC");
}

#[derive(Debug)]
struct RichReportSource;

#[async_trait]
impl KeyHealthSource for RichReportSource {
    async fn providers(
        &self,
        _provider: Option<&str>,
        _now_ms: i64,
    ) -> Result<Vec<KeyHealthProvider>, String> {
        Ok(vec![KeyHealthProvider {
            provider_id: "test".to_owned(),
            keys: vec![healthy("cred_a", "Primary", true)],
        }])
    }

    async fn report_for_session(
        &self,
        _session_id: Option<&str>,
        _provider: Option<&str>,
        include_models: bool,
        _now_ms: i64,
    ) -> Result<KeyHealthReport, String> {
        let mut report = KeyHealthReport {
            providers: self.providers(None, 0).await?,
            ..KeyHealthReport::default()
        };
        if include_models {
            report.provider_models.insert(
                "test".to_owned(),
                vec![
                    KeyHealthModel {
                        model_id: "alpha".to_owned(),
                        reference: "test/alpha".to_owned(),
                        name: "Alpha".to_owned(),
                        tools: true,
                        remaining_percent: Some(0.0),
                        remaining_requests: Some(0),
                        quota_reserve_percent: Some(20),
                        quota_limited: Some(true),
                        allowed_agents: vec!["foreman".to_owned()],
                        ..KeyHealthModel::default()
                    },
                    KeyHealthModel {
                        model_id: "beta".to_owned(),
                        reference: "test/beta".to_owned(),
                        name: "Beta".to_owned(),
                        tools: true,
                        remaining_percent: Some(100.0),
                        quota_reserve_percent: Some(0),
                        quota_limited: Some(false),
                        ..KeyHealthModel::default()
                    },
                ],
            );
            report.session_selections.push(KeyHealthSessionSelection {
                session_id: "ses_org_1".to_owned(),
                agent: "organizer".to_owned(),
                title: Some("Class A".to_owned()),
                peer_id: Some("ses_root".to_owned()),
                coordinator_id: None,
                model: "test/alpha".to_owned(),
                credential_id: Some("cred_a".to_owned()),
                credential_label: Some("Primary".to_owned()),
                credential_source: None,
            });
        }
        Ok(report)
    }
}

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
