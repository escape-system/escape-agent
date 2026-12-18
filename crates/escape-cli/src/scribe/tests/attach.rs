use std::sync::Arc;

use escape_llm::{Catalog, SharedLlmClient};
use tempfile::TempDir;

use crate::scribe::attach as scribe_attach;

use super::support::{CATALOG, LateModelHook, catalog_with_gamma, config_at, store_at};

#[tokio::test]
async fn unresolvable_reference_means_no_scribe() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(root.path(), r#"{"observer": {"model": "test/missing"}}"#);
    let catalog = Catalog::from_snapshot(CATALOG).expect("catalog");
    let store = store_at(root.path()).await;
    let client = Arc::new(SharedLlmClient::new(
        escape_llm::LlmClient::new().expect("client"),
    ));
    assert!(scribe_attach(&config, &catalog, client, store).is_none());
}

#[tokio::test]
async fn hook_discovered_digest_model_attaches_the_scribe() {
    let root = TempDir::new().expect("tempdir");
    let config = config_at(
        root.path(),
        r#"{"subagents": {"digest_model": "test/gamma"}}"#,
    );
    let store = store_at(root.path()).await;
    let catalog = Catalog::from_snapshot(CATALOG).expect("catalog");
    let client = Arc::new(SharedLlmClient::new(
        escape_llm::LlmClient::new().expect("client"),
    ));

    // Without the hook the model is unknown, so the scribe stays disabled...
    assert!(scribe_attach(&config, &catalog, Arc::clone(&client), Arc::clone(&store)).is_none());

    // ...and once the hook can resolve it (as the Antigravity hook does for
    // models discovered after startup) the scribe attaches.
    client.set_hook(Some(Arc::new(LateModelHook {
        catalog: catalog_with_gamma(),
    })));
    let scribe = scribe_attach(&config, &catalog, client, store).expect("scribe attaches");
    assert_eq!(scribe.model.reference, "test/gamma");
}
