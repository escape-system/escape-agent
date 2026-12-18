//! Shared helpers for the `models` policy integration tests: usage seeding and
//! spawn input construction.

use escape_store::NewMessage;
use serde_json::{Value, json};

use crate::support::*;

/// Seed one priced assistant message so `Store::model_usage` reports it.
pub(super) async fn seed_usage(harness: &Harness, provider: &str, model: &str, cost: f64) {
    harness
        .store
        .append_message(NewMessage {
            id: format!("msg_seed_{provider}_{model}"),
            session_id: harness.session.clone(),
            kind: "assistant".to_owned(),
            data: json!({
                "model": { "providerID": provider, "id": model },
                "cost": cost,
                "tokens": { "input": 10, "output": 5, "reasoning": 0 },
            }),
            time_created: escape_types::now_millis(),
        })
        .await
        .expect("seed usage");
}

pub(super) fn spawn_input(background: bool) -> Value {
    json!({
        "agent": "general",
        "description": "quota probe",
        "prompt": "work",
        "background": background,
    })
}
