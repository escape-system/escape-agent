
#[tokio::test]
async fn digest_extracts_tool_args_errors_and_targeted_tool_call_detail() {
    let scribe = FakeScribe::new("target detail");
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None)
        .await
        .attach_scribe(Arc::clone(&scribe) as _);
    let child = create_child(&harness, &harness.session, "ses_digest_tool_id", "general").await;
    append_runtime_message(
        &harness,
        &child,
        "msg_digest_tool_step",
        "assistant",
        json!({
            "content": [
                {
                    "type": "tool",
                    "id": "call_target_42",
                    "name": "edit",
                    "state": {
                        "status": "error",
                        "input": { "path": "crates/app/src/main.rs", "oldString": "foo" },
                        "error": { "message": "Found 2 matches for oldString" }
                    }
                }
            ]
        }),
    )
    .await;

    subagent_tool(&harness, "digest")
        .execute(
            &tool_context(&harness, &harness.session),
            json!({
                "session_id": child,
                "tool_call_id": "call_target_42",
                "question": "Why did edit fail?"
            }),
        )
        .await
        .expect("digest");

    let prompt = scribe.prompts.lock().expect("prompts")[0].clone();
    assert!(
        prompt.contains("TARGET TOOL CALL (call_target_42, edit: error):"),
        "{prompt}"
    );
    assert!(prompt.contains("crates/app/src/main.rs"), "{prompt}");
    assert!(prompt.contains("Found 2 matches for oldString"), "{prompt}");
    assert!(
        prompt.contains("tool edit: error (path=crates/app/src/main.rs)"),
        "{prompt}"
    );
}
