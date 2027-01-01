
#[tokio::test]
async fn agent_request_overrides_and_snapshots_false_work() {
    let harness = Harness::new(
        vec![
            named_tool_script(
                "write",
                "call_write",
                json!({
                    "path": "note.txt",
                    "content": "hello",
                    "expectation": expectation(),
                }),
            ),
            text_script("all done"),
        ],
        Arc::new(AllowAll),
        json!({
            "snapshots": false,
            "agents": {
                "engineer": {
                    "request": {
                        "headers": { "x-agent-header": "abc" },
                        "body": {
                            "temperature": 0.25,
                            "top_p": 0.85,
                            "seed": 42
                        }
                    }
                }
            }
        }),
        None,
    )
    .await;

    let sid = "ses_agent_snap";
    create_session_with_title(&harness, sid, None, Some("explicit config session"), None).await;
    enqueue_prompt(&harness, sid, "write file").await;
    harness.runtime.notify(sid).await.expect("notify");
    harness
        .runtime
        .wait_idle(sid, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    assert!(!requests.is_empty());
    assert_eq!(requests[0].options.temperature, Some(0.25));
    assert_eq!(requests[0].options.top_p, Some(0.85));
    assert_eq!(
        requests[0]
            .options
            .headers
            .get("x-agent-header")
            .map(String::as_str),
        Some("abc")
    );
    assert_eq!(requests[0].model.body().get("seed"), Some(&json!(42)));

    let snapshots = harness
        .store
        .snapshots_after(sid, -1)
        .await
        .expect("snapshots");
    assert!(
        snapshots.is_empty(),
        "expected zero snapshots when snapshots: false, got {snapshots:?}"
    );
}

#[tokio::test]
async fn session_environment_and_tool_output_limits_reach_tools() {
    #[cfg(windows)]
    let long_cmd = "cargo test --help".to_owned();
    #[cfg(not(windows))]
    let long_cmd = format!(
        "echo $CUSTOM_SESSION_ENV; echo line1; echo line2; printf '%s' '{}'",
        "y".repeat(420)
    );
    #[cfg(windows)]
    let env_cmd = "Write-Output \"env=$env:CUSTOM_SESSION_ENV\"";
    #[cfg(not(windows))]
    let env_cmd = "printf 'env=%s\\n' \"$CUSTOM_SESSION_ENV\"";
    let harness = Harness::new(
        vec![
            named_tool_script(
                "shell",
                "call_shell_env",
                json!({
                    "command": env_cmd,
                    "expectation": expectation(),
                }),
            ),
            named_tool_script(
                "shell",
                "call_shell_bounds",
                json!({
                    "command": long_cmd,
                    "expectation": expectation(),
                }),
            ),
            text_script("all done"),
        ],
        Arc::new(AllowAll),
        json!({
            "tool_output": {
                "max_lines": 2,
                "max_bytes": 300
            }
        }),
        None,
    )
    .await;

    let sid = "ses_tool_cfg";
    create_session_with_title(
        &harness,
        sid,
        None,
        Some("explicit tool session"),
        Some(json!({
            "environment": {
                "CUSTOM_SESSION_ENV": "env_value_123"
            }
        })),
    )
    .await;
    enqueue_prompt(&harness, sid, "run shells").await;
    harness.runtime.notify(sid).await.expect("notify");
    harness
        .runtime
        .wait_idle(sid, IDLE_WAIT)
        .await
        .expect("idle");

    let requests = harness.model.requests();
    let env_result = request_tool_result(&requests[1], 0);
    assert!(
        env_result.contains("env=env_value_123"),
        "expected session env in shell output, got: {env_result:?}"
    );

    let bounded_result = request_tool_result(&requests[2], 1);
    assert!(
        bounded_result.contains("truncated") || bounded_result.contains("[showing lines "),
        "expected shell/runtime truncation notice for max_lines=2 / max_bytes=300, got: {bounded_result:?}"
    );
}
