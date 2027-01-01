
#[tokio::test]
async fn import_sanitizes_routing_and_approval_state_while_preserving_history() {
    let harness = harness().await;
    let app = router(harness.state.clone());

    let body = json!({
        "info": {
            "id": "ses_sanitized_import",
            "title": "sanitized",
            "metadata": {
                "acpSessionID": "acp-live-123",
                "subagent": {"kind": "worker", "parent": "ses_old"},
                "coordinatorID": "ses_coord_old",
                "peerID": "ses_peer_old",
                "pendingApproval": {"id": "apr_1"},
                "pendingPermission": {"id": "perm_1"},
                "pendingForm": {"id": "frm_1"},
                "tool_approval": {"pending": true},
                "operations": {"tool_approval": {"id": "op_1"}, "keep_op": true},
                "customNote": "preserve-me"
            }
        },
        "messages": [
            {
                "id": "msg_old_user",
                "type": "user",
                "text": "hello world",
                "pendingApproval": {"id": "apr_u"},
                "time": {"created": 100}
            },
            {
                "id": "msg_only_approval",
                "type": "tool_confirmation",
                "requestID": "req_1",
                "time": {"created": 101}
            },
            {
                "id": "msg_only_permission",
                "type": "permission_request",
                "permission": "shell",
                "time": {"created": 102}
            },
            {
                "id": "msg_only_form",
                "type": "form",
                "title": "Ask user",
                "time": {"created": 103}
            },
            {
                "id": "msg_emptied_assistant",
                "type": "assistant",
                "agent": "engineer",
                "model": {"providerID": "test", "id": "model"},
                "content": [
                    {
                        "type": "actionRequired",
                        "data": {"type": "toolConfirmation", "id": "tc_1"}
                    },
                    {
                        "type": "toolConfirmationResponse",
                        "id": "tc_1"
                    }
                ],
                "metadata": {
                    "operations": {"tool_approval": {"id": "op_2"}},
                    "inference": {"provider_session_id": "prov_old"}
                },
                "time": {"created": 104}
            },
            {
                "id": "msg_mixed_assistant",
                "type": "assistant",
                "agent": "engineer",
                "model": {"providerID": "test", "id": "model"},
                "content": [
                    {"type": "text", "text": "running tool"},
                    {
                        "type": "tool_confirmation",
                        "id": "tc_2"
                    },
                    {
                        "type": "tool",
                        "id": "call_live",
                        "name": "read",
                        "executed": false,
                        "tool_meta": {"goose.executable": true, "keep": "yes"},
                        "state": {"status": "running", "input": {"path": "a.txt"}}
                    },
                    {
                        "type": "tool",
                        "id": "call_done",
                        "name": "read",
                        "executed": true,
                        "state": {
                            "status": "completed",
                            "input": {"path": "b.txt"},
                            "content": [{"type": "text", "text": "ok"}]
                        }
                    }
                ],
                "metadata": {
                    "operations": {"tool_approval": {"id": "op_3"}, "note": "kept"},
                    "inference": {"provider_session_id": "prov_secret", "model": "m"}
                },
                "time": {"created": 105}
            },
            {
                "id": "msg_compaction",
                "type": "compaction",
                "status": "completed",
                "reason": "manual",
                "summary": "summary text",
                "keepID": "msg_old_user",
                "time": {"created": 106}
            }
        ]
    });

    let (status, imported) = call(
        &app,
        Method::POST,
        "/api/experimental/session/import",
        Some(body),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "import: {imported:?}");
    let info = imported.unwrap()["data"].clone();
    let meta = info["metadata"].as_object().expect("metadata object");
    for forbidden in [
        "acpSessionID",
        "subagent",
        "coordinatorID",
        "peerID",
        "pendingApproval",
        "pendingPermission",
        "pendingForm",
        "tool_approval",
    ] {
        assert!(
            !meta.contains_key(forbidden),
            "forbidden metadata key {forbidden} leaked: {meta:?}"
        );
    }
    assert_eq!(meta["customNote"], "preserve-me");
    assert_eq!(meta["operations"], json!({"keep_op": true}));

    let messages = message_list(&app, "ses_sanitized_import").await;
    assert_eq!(
        messages.len(),
        3,
        "only user, mixed assistant, and compaction should remain: {messages:?}"
    );

    let user = &messages[0];
    assert_eq!(user["type"], "user");
    assert_eq!(user["text"], "hello world");
    assert!(user.get("pendingApproval").is_none());
    let new_user_id = user["id"].as_str().unwrap().to_owned();
    assert_ne!(new_user_id, "msg_old_user");

    let assistant = &messages[1];
    assert_eq!(assistant["type"], "assistant");
    let parts = assistant["content"].as_array().unwrap();
    assert_eq!(parts.len(), 3, "tool_confirmation stripped: {parts:?}");
    assert_eq!(parts[0], json!({"type": "text", "text": "running tool"}));
    assert_eq!(parts[1]["id"], "call_live");
    assert!(
        parts[1].get("executed").is_none(),
        "executed:false must be stripped: {}",
        parts[1]
    );
    assert_eq!(parts[1]["tool_meta"], json!({"keep": "yes"}));
    assert_eq!(parts[2]["id"], "call_done");
    assert_eq!(parts[2]["executed"], true);
    assert_eq!(assistant["metadata"]["operations"], json!({"note": "kept"}));
    assert_eq!(assistant["metadata"]["inference"], json!({"model": "m"}));

    let compaction = &messages[2];
    assert_eq!(compaction["type"], "compaction");
    assert_eq!(compaction["summary"], "summary text");
    assert_eq!(
        compaction["keepID"], new_user_id,
        "compaction keepID must still be remapped to the new user message id"
    );
}
