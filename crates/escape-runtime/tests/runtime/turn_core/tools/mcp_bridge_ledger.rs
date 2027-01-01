
#[tokio::test]
async fn mcp_bridge_write_records_mutation_ledger_once() {
    let harness = Harness::new(vec![], Arc::new(AllowAll), json!({}), None).await;
    std::fs::create_dir_all(harness.work.join("src")).expect("src dir");
    let result = harness
        .runtime
        .mcp_bridge_call_tool(
            &harness.session,
            true,
            "write",
            json!({"path": "src/lib.rs", "content": "pub fn bridged() -> u8 { 1 }\n"}),
        )
        .await
        .expect("bridge result")
        .expect("bridged write succeeds");
    assert!(
        result
            .output
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty())
            || result.content.is_some(),
        "bridged write must return tool output/content"
    );
    assert_eq!(
        std::fs::read_to_string(harness.work.join("src/lib.rs")).expect("written file"),
        "pub fn bridged() -> u8 { 1 }\n"
    );
    let mutations = harness.sink.data("mutation.recorded");
    assert_eq!(
        mutations.len(),
        1,
        "bridged write must record exactly one mutation.recorded event: {mutations:?}"
    );
    let mutation = &mutations[0];
    assert_eq!(mutation["tool"], "write");
    assert_eq!(mutation["action"], "fs.write");
    assert_eq!(mutation["sessionID"], harness.session);
    assert!(
        mutation["files"]
            .as_array()
            .is_some_and(|files| files.iter().any(|file| file == "src/lib.rs")),
        "mutation event must carry the written file: {mutation:?}"
    );
    assert!(
        mutation["toolCallID"]
            .as_str()
            .is_some_and(|id| id.starts_with("mcp_")),
        "mutation event must carry the bridged tool call id: {mutation:?}"
    );
}

#[tokio::test]
async fn mcp_bridge_ask_deny_emits_durable_policy_denied() {
    // Ask rule + denying permission handler: exactly one denial, durable
    // policy.denied event, no file written.
    let ask_harness = Harness::new(
        vec![],
        Arc::new(DenyAll),
        json!({"permissions": [{"action": "edit", "resource": "*", "effect": "ask"}]}),
        None,
    )
    .await;
    let err = ask_harness
        .runtime
        .mcp_bridge_call_tool(
            &ask_harness.session,
            true,
            "write",
            json!({"path": "ask-denied.txt", "content": "no"}),
        )
        .await
        .expect("bridge result")
        .expect_err("denied Ask must fail the tool call");
    assert!(
        err.metadata
            .as_ref()
            .is_some_and(|meta| meta["policy"]["reasonCode"] == "user_denied"),
        "expected user_denied policy metadata: {:?}",
        err.metadata
    );
    assert!(!ask_harness.work.join("ask-denied.txt").exists());
    let denied = ask_harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "expected one policy.denied: {denied:?}");
    assert_eq!(denied[0]["tool"], "write");
    assert_eq!(denied[0]["reasonCode"], "user_denied");
    assert_eq!(denied[0]["action"], "edit");

    // Static Deny rule: no permission prompt, durable policy.denied.
    let deny_harness = Harness::new(
        vec![],
        Arc::new(AllowAll),
        json!({"permissions": [{"action": "edit", "resource": "*", "effect": "deny"}]}),
        None,
    )
    .await;
    let err = deny_harness
        .runtime
        .mcp_bridge_call_tool(
            &deny_harness.session,
            true,
            "write",
            json!({"path": "rule-denied.txt", "content": "no"}),
        )
        .await
        .expect("bridge result")
        .expect_err("deny rule must fail the tool call");
    assert!(
        err.metadata
            .as_ref()
            .is_some_and(|meta| meta["policy"]["reasonCode"] == "permission_rule_denied"),
        "expected permission_rule_denied policy metadata: {:?}",
        err.metadata
    );
    assert!(!deny_harness.work.join("rule-denied.txt").exists());
    let denied = deny_harness.sink.data("policy.denied");
    assert_eq!(denied.len(), 1, "expected one policy.denied: {denied:?}");
    assert_eq!(denied[0]["tool"], "write");
    assert_eq!(denied[0]["reasonCode"], "permission_rule_denied");
}
