//! Credential pinning, parent-key inheritance, label aliases, and healthy-key rotation.

use std::sync::Arc;

use serde_json::json;

use crate::support::*;

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn subagent_key_pins_credential_and_inherits_parent_credential() {
    let harness = Harness::new(
        vec![
            text_script("child pinned output"),
            text_script("inherited child output"),
            text_script("normalized label output"),
            text_script("provider alias output"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    harness
        .store
        .create_credential(escape_store::NewCredential {
            id: Some("cred_parent".to_owned()),
            integration_id: "test".to_owned(),
            label: Some("OpenCode 1".to_owned()),
            value: json!({"type": "key", "key": "sk-parent"}),
            active: Some(true),
        })
        .await
        .expect("cred 1");
    harness
        .store
        .create_credential(escape_store::NewCredential {
            id: Some("cred_worker".to_owned()),
            integration_id: "test".to_owned(),
            label: Some("OpenCode 2".to_owned()),
            value: json!({"type": "key", "key": "sk-worker"}),
            active: Some(false),
        })
        .await
        .expect("cred 2");
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_parent"
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch parent model");

    let spawn = subagent_tool(&harness, "subagent");
    // Explicit label matches `cred_worker`
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "pinned key child",
                "prompt": "use key 2",
                "key": "OpenCode 2",
                "background": false,
            }),
        )
        .await
        .expect("spawn with explicit key");
    // Omitted `key` inherits parent's `cred_parent` via ModelSource::Parent
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "inherited key child",
                "prompt": "use parent key",
                "background": false,
            }),
        )
        .await
        .expect("spawn inheriting parent key");

    // Normalized label (case/punctuation-insensitive, e.g. `opencode-2` -> `OpenCode 2`)
    // and provider/default aliases resolve cleanly instead of failing with InvalidKeyError.
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "normalized label child",
                "prompt": "use normalized label",
                "key": "opencode-2",
                "background": false,
            }),
        )
        .await
        .expect("spawn with normalized key label");
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "provider alias key child",
                "prompt": "use provider alias",
                "key": "test",
                "background": false,
            }),
        )
        .await
        .expect("spawn with provider alias falls back cleanly");

    let requests = harness.model.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].options.api_key.as_deref(), Some("sk-worker"));
    assert_eq!(requests[1].options.api_key.as_deref(), Some("sk-parent"));
    assert_eq!(requests[2].options.api_key.as_deref(), Some("sk-worker"));
    assert_eq!(requests[3].options.api_key.as_deref(), Some("sk-parent"));

    // Invalid key returns clear error listing available keys
    let err = spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "bad key",
                "prompt": "fail",
                "key": "nonexistent_key",
                "background": false,
            }),
        )
        .await
        .expect_err("unknown key fails");
    assert!(err.message.contains("InvalidKeyError"), "{}", err.message);
    assert!(err.message.contains("cred_worker"), "{}", err.message);
}

#[tokio::test]
async fn subagent_balances_healthy_keys_and_rotates_off_cooling_parent_key() {
    use std::collections::HashSet;

    let harness = Harness::new(
        vec![
            text_script("first child"),
            text_script("second child"),
            text_script("rotated child"),
        ],
        Arc::new(AllowAll),
        json!({"subagents": {"background_default": false}}),
        None,
    )
    .await;
    for (id, label, key, active) in [
        ("cred_1", "Key One", "sk-balanced-1", true),
        ("cred_2", "Key Two", "sk-balanced-2", false),
    ] {
        harness
            .store
            .create_credential(escape_store::NewCredential {
                id: Some(id.to_owned()),
                integration_id: "test".to_owned(),
                label: Some(label.to_owned()),
                value: json!({"type": "key", "key": key}),
                active: Some(active),
            })
            .await
            .expect("cred");
    }

    let spawn = subagent_tool(&harness, "subagent");
    for idx in 1..=2 {
        spawn
            .execute(
                &tool_context(&harness, &harness.session),
                json!({
                    "description": format!("balanced {idx}"),
                    "prompt": "work",
                    "background": false,
                }),
            )
            .await
            .expect("balanced spawn");
    }
    let first_two_keys: HashSet<String> = harness
        .model
        .requests()
        .iter()
        .filter_map(|req| req.options.api_key.clone())
        .collect();
    assert_eq!(
        first_two_keys,
        HashSet::from(["sk-balanced-1".to_owned(), "sk-balanced-2".to_owned()]),
        "unpinned parent automatically balances spawns across healthy keys"
    );

    // Pin parent to cred_1, then mark cred_1 cooling: child must rotate away from cred_1 to cred_2.
    harness
        .store
        .patch_session(
            &harness.session,
            escape_store::SessionPatch {
                model: Some(json!({
                    "providerID": "test",
                    "id": "alpha",
                    "credentialID": "cred_1"
                })),
                ..escape_store::SessionPatch::default()
            },
        )
        .await
        .expect("patch parent");
    harness.runtime.key_pool().mark(
        "test",
        Some("cred_1"),
        escape_llm::FailureKind::Quota,
        escape_types::now_millis(),
    );
    spawn
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "description": "avoid cooling parent key",
                "prompt": "work",
                "background": false,
            }),
        )
        .await
        .expect("spawn rotates off cooling parent key");
    let requests = harness.model.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(
        requests[2].options.api_key.as_deref(),
        Some("sk-balanced-2")
    );
}
