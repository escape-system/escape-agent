
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn session_flags_api_and_slash_commands_cover_root_tools_and_foreman() {
    let sid = "ses_http_flags";
    let (_db, app) = runtime_app(sid).await;

    // Default Basic: full tools (auto), foreman off (auto), no nulls or unset optionals.
    let (status, initial) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{initial:?}");
    let init_data = data(initial);
    assert_eq!(init_data["effective"]["rootTools"], "full");
    assert_eq!(init_data["effective"]["rootToolsSource"], "auto");
    assert_eq!(init_data["effective"]["foremanEnabled"], false);
    assert_eq!(init_data["effective"]["foremanSource"], "auto");
    assert!(init_data["flags"].get("rootTools").is_none());
    assert!(init_data["flags"].get("foreman").is_none());
    assert!(!init_data.to_string().contains("null"));

    // Upgrading to L4 switches defaults to orchestrator + foreman enabled.
    let (status, l4) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 4 }, "heavy": { "primary": true } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{l4:?}");
    let l4_data = data(l4);
    assert_eq!(l4_data["effective"]["rootTools"], "orchestrator");
    assert_eq!(l4_data["effective"]["rootToolsSource"], "auto");
    assert_eq!(l4_data["effective"]["foremanEnabled"], true);
    assert_eq!(l4_data["effective"]["foremanSource"], "auto");
    assert_eq!(l4_data["effective"]["heavyPrimaryEffective"], false);
    assert_eq!(l4_data["effective"]["organizerAllowed"], true);

    // Slash commands `/roottools` and `/foreman` persist sticky manual overrides across level changes.
    for (cmd, field, expected, src_field) in [
        (
            "/roottools readonly",
            "rootTools",
            json!("readonly"),
            "rootToolsSource",
        ),
        (
            "/foreman off",
            "foremanEnabled",
            json!(false),
            "foremanSource",
        ),
    ] {
        let (status, _) = call(
            &app,
            Method::POST,
            &format!("/api/session/{sid}/prompt"),
            Some(json!({ "text": cmd })),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{cmd}");
        let (status, got) = call(
            &app,
            Method::GET,
            &format!("/api/session/{sid}/flags"),
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let d = data(got);
        assert_eq!(d["effective"][field], expected, "{cmd}: {d:?}");
        assert_eq!(d["effective"][src_field], "manual", "{cmd}: {d:?}");
    }

    // Switching back to L1 preserves manual overrides until explicitly reset with `auto` / `null`.
    let (status, l1) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "complex": { "enabled": true, "level": 1 } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let l1_data = data(l1);
    assert_eq!(l1_data["effective"]["rootTools"], "readonly");
    assert_eq!(l1_data["effective"]["foremanEnabled"], false);

    let (status, reset) = call(
        &app,
        Method::PUT,
        &format!("/api/session/{sid}/flags"),
        Some(json!({ "rootTools": null, "foreman": { "enabled": null } })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{reset:?}");
    let reset_data = data(reset);
    assert_eq!(reset_data["effective"]["rootTools"], "full");
    assert_eq!(reset_data["effective"]["rootToolsSource"], "auto");
    assert_eq!(reset_data["effective"]["foremanEnabled"], true);
    assert_eq!(reset_data["effective"]["foremanSource"], "auto");
    assert!(reset_data["flags"].get("rootTools").is_none());
    assert!(reset_data["flags"].get("foreman").is_none());

    // `/complex 4` must unlock Complex Level 4 (`max_depth = 5`, `organizerAllowed = true`, `orchestrator`),
    // while `/complex 6` sets Level 4 with custom `max_depth = 6`.
    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "/complex 4" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, c4) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    let c4_data = data(c4);
    assert_eq!(c4_data["flags"]["complex"]["level"], 4);
    assert_eq!(c4_data["effective"]["maxDepth"], 5);
    assert_eq!(c4_data["effective"]["organizerAllowed"], true);
    assert_eq!(c4_data["effective"]["rootTools"], "orchestrator");

    let (status, _) = call(
        &app,
        Method::POST,
        &format!("/api/session/{sid}/prompt"),
        Some(json!({ "text": "/complex 6" })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, c6) = call(
        &app,
        Method::GET,
        &format!("/api/session/{sid}/flags"),
        None,
    )
    .await;
    let c6_data = data(c6);
    assert_eq!(c6_data["flags"]["complex"]["level"], 4);
    assert_eq!(c6_data["effective"]["maxDepth"], 6);
}
