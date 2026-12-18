//! Shared helpers for the credential-rotation tests.

use escape_store::NewCredential;
use serde_json::json;

use crate::support::*;

/// Store one key for the `test` integration.
///
/// The first credential of an integration becomes active; `active: Some(false)`
/// keeps the current selection, so seeding `primary` then `backup` yields exactly
/// one active row and a two-row pool ordered primary-first.
pub(super) async fn seed_key(harness: &Harness, id: &str, secret: &str, active: bool) {
    harness
        .store
        .create_credential(NewCredential {
            id: Some(id.to_owned()),
            integration_id: "test".to_owned(),
            label: None,
            value: json!({"type": "key", "key": secret}),
            active: Some(active),
        })
        .await
        .expect("credential");
}

/// A pre-stream `quota` failure: the class a spent key reports.
pub(super) fn quota_failure() -> Script {
    Script::Failure {
        kind: escape_llm::FailureKind::Quota,
        message: "quota exhausted for this key".to_owned(),
    }
}

pub(super) fn auth_failure() -> Script {
    Script::Failure {
        kind: escape_llm::FailureKind::Auth,
        message: "invalid api key".to_owned(),
    }
}
