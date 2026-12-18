//! Shared harness-rule test helpers (L4 fixture patch and denial metadata).

use serde_json::{Value, json};

use crate::support::*;

pub(super) async fn enable_l4(harness: &Harness) {
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "subagentMode": "complex",
                    "flags": { "complex": { "enabled": true, "level": 4 } }
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch organizer L4 flags");
}

pub(super) async fn patch_complex_level(harness: &Harness, level: u8) {
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                metadata: Some(json!({
                    "flags": { "complex": { "enabled": level > 0, "level": level } }
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch complex level");
}

pub(super) fn denial_reason(error: &escape_tools::ToolError) -> &str {
    error
        .metadata
        .as_ref()
        .and_then(|meta| meta.pointer("/policy/reasonCode"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub(super) fn denial_alternative(error: &escape_tools::ToolError) -> &str {
    error
        .metadata
        .as_ref()
        .and_then(|meta| meta.pointer("/policy/alternative/description"))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

pub(super) async fn tree_len(store: &escape_store::Store, root: &str) -> usize {
    store.session_tree(root, 100).await.expect("tree").len()
}
