use std::sync::Arc;

use escape_llm::SharedLlmClient;
use escape_runtime::ScribeModel;
use escape_store::NewCredential;
use serde_json::json;
use tempfile::TempDir;

use crate::scribe::LlmScribe;
use crate::scribe::model::SCRIBE_MAX_TOKENS;

use super::support::{StreamProvider, catalog_pointed_at, store_at};

#[tokio::test]
async fn complete_sends_the_stored_credential_and_concatenates_deltas() {
    let root = TempDir::new().expect("tempdir");
    let store = store_at(root.path()).await;
    // Ids sort ascending, so the inactive row is listed first: only the
    // active flag can select the right key.
    store
        .create_credential(NewCredential {
            id: Some("cred_a".to_owned()),
            integration_id: "test".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "inactive-key"}),
            active: Some(false),
        })
        .await
        .expect("inactive credential");
    store
        .create_credential(NewCredential {
            id: Some("cred_b".to_owned()),
            integration_id: "test".to_owned(),
            label: None,
            value: json!({"type": "key", "key": "active-key"}),
            active: Some(true),
        })
        .await
        .expect("active credential");

    let mut provider = StreamProvider::start().await;
    let catalog = catalog_pointed_at(provider.base_url());
    let model = catalog.resolve("test/alpha").expect("model resolves");
    let client = Arc::new(SharedLlmClient::new(
        escape_llm::LlmClient::new().expect("client"),
    ));
    let scribe = LlmScribe::new(client, model, Arc::clone(&store));

    let text = scribe
        .complete("return the candidates")
        .await
        .expect("complete succeeds");
    assert_eq!(text, "focused summary");
    assert_eq!(
        provider.authorizations(),
        vec![Some("Bearer active-key".to_owned())]
    );

    let bodies = provider.bodies();
    assert_eq!(bodies.len(), 1);
    let body = &bodies[0];
    let messages = body["messages"].as_array().expect("messages array");
    assert_eq!(messages.len(), 1, "no system message is sent");
    assert_eq!(messages[0]["role"], "user");
    assert_eq!(messages[0]["content"], "return the candidates");
    assert_eq!(body["max_tokens"], json!(SCRIBE_MAX_TOKENS));
    assert_eq!(body["temperature"], json!(0.0));
    provider.shutdown().await;
}
