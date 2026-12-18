//! `key_health` reporting of harness turn-hook pool health.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[tokio::test]
async fn key_health_includes_harness_turn_hook_pool_health() {
    struct MockAcpHook;

    #[async_trait::async_trait]
    impl escape_runtime::HarnessTurnHook for MockAcpHook {
        fn handles(&self, _model: &escape_types::ModelRef) -> bool {
            false
        }

        fn pool_health(&self, _now_ms: i64) -> Vec<escape_tools::key_health::KeyHealthProvider> {
            vec![escape_tools::key_health::KeyHealthProvider {
                provider_id: "antigravity-acp".to_owned(),
                keys: vec![escape_tools::key_health::KeyHealthKey {
                    credential_id: Some("work".to_owned()),
                    label: Some("work@example.com".to_owned()),
                    active: true,
                    limited: false,
                    cooldown_until_ms: None,
                    kind: None,
                    failures: None,
                    source: Some("acp_profile".to_owned()),
                }],
            }]
        }

        async fn run_turn(
            &self,
            _request: escape_runtime::HarnessTurnRequest,
            _cancel: escape_runtime::HarnessCancelToken,
            _events: tokio::sync::mpsc::UnboundedSender<escape_runtime::HarnessStreamEvent>,
        ) -> escape_runtime::HarnessTurnOutcome {
            unreachable!("handles returns false")
        }
    }

    let harness = Harness::new(
        vec![
            named_tool_script(
                "key_health",
                "call_kh_acp",
                json!({"include_models": false}),
            ),
            text_script("done"),
        ],
        Arc::new(AllowAll),
        json!({}),
        None,
    )
    .await;
    let runtime = harness.restart().with_harness_turn(Arc::new(MockAcpHook));
    runtime.start().await.expect("start");
    harness.enqueue("inspect key_health").await;
    runtime.notify(&harness.session).await.expect("notify");
    runtime
        .wait_idle(&harness.session, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    let kh_text = request_tool_result(&requests[1], 0);
    let kh_json: serde_json::Value = serde_json::from_str(&kh_text).expect("json key_health");
    let providers = kh_json["providers"].as_array().expect("providers array");
    let acp = providers
        .iter()
        .find(|p| p["providerID"] == "antigravity-acp")
        .expect("antigravity-acp provider must appear in key_health");
    assert_eq!(acp["keys"][0]["credentialID"], "work");
    assert_eq!(acp["keys"][0]["source"], "acp_profile");
    assert_eq!(acp["keys"][0]["active"], true);
}
