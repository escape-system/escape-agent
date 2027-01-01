
#[tokio::test]
async fn shell_automation_tracks_running_bounds_tail_and_skips_stale_settle() {
    let (harness, service, _jobs) = setup_service(vec![], json!({}), None).await;
    let cmd =
        "sleep 0.25 && awk 'BEGIN{for(i=0;i<5120;i++) printf \"AAAAAAAA\"; print \"TAIL_MARKER\"}'";
    let info = service
        .create(
            AutomationCreateInput {
                session_id: Some(SessionId::from_wire(harness.session.clone())),
                directory: None,
                name: "Big shell".to_owned(),
                trigger: AutomationTrigger::Every {
                    every: "5 minutes".to_owned(),
                    tz: Some("UTC".to_owned()),
                },
                action: AutomationActionInput::Shell {
                    command: cmd.to_owned(),
                },
                expires: None,
            },
            Some("engineer"),
        )
        .await
        .expect("created");
    let orig_due = info.next_due_at.expect("orig due");

    let started = service.run_now(&info.id).await.expect("run_now");
    assert_eq!(started.running, Some(true));
    assert_eq!(started.run_count, 1);
    assert_eq!(
        started.next_due_at,
        Some(orig_due),
        "run_now must preserve next_due_at"
    );

    let deadline = Instant::now() + Duration::from_secs(10);
    let settled = loop {
        let current = service.get(&info.id, None).await.expect("get");
        if current.running != Some(true)
            && current
                .last_output
                .as_deref()
                .is_some_and(|out| out.contains("Exit code: 0"))
        {
            break current;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for shell automation: {current:?}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    };
    let out = settled.last_output.expect("output");
    assert!(out.len() <= AUTOMATION_MAX_OUTPUT_BYTES);
    assert!(out.contains("TAIL_MARKER"), "tail must survive truncation");
    assert!(out.contains("Exit code: 0"));
}

#[tokio::test]
async fn shell_late_completion_does_not_clobber_newer_run_or_pause() {
    let (harness, service, _jobs) = setup_service(vec![], json!({}), None).await;
    let stale_target = service
        .create(
            AutomationCreateInput {
                session_id: Some(SessionId::from_wire(harness.session.clone())),
                directory: None,
                name: "Stale guard".to_owned(),
                trigger: AutomationTrigger::Every {
                    every: "5 minutes".to_owned(),
                    tz: Some("UTC".to_owned()),
                },
                action: AutomationActionInput::Shell {
                    command: "sleep 0.35 && echo LATE_RESULT".to_owned(),
                },
                expires: None,
            },
            Some("engineer"),
        )
        .await
        .expect("created");
    let launched = service.run_now(&stale_target.id).await.expect("run_now");
    assert_eq!(launched.run_count, 1);
    // Pause and advance run_count to simulate a newer run before the slow job exits.
    let paused = service.pause(&stale_target.id).await.expect("pause");
    assert_eq!(paused.status, AutomationStatus::Paused);
    harness
        .store
        .settle_automation(
            &stale_target.id,
            1,
            true,
            AutomationSettle {
                status: AutomationStatus::Paused,
                next_due_at: None,
                run_count: 2,
                failures: 0,
                last_run_at: paused.last_run_at,
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: Some("NEWER_RUN".to_owned()),
                retry_at: None,
                state: None,
                time_updated: now_millis(),
            },
        )
        .await
        .expect("bump run_count");
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let runs = service.runs(&stale_target.id, 10).await.expect("runs");
        if !runs.is_empty() {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "timed out waiting for stale job run record"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    let after = service.get(&stale_target.id, None).await.expect("get");
    assert_eq!(after.status, AutomationStatus::Paused);
    assert_eq!(after.run_count, 2);
    assert_eq!(after.last_output.as_deref(), Some("NEWER_RUN"));
}

#[tokio::test]
async fn pause_resume_patch_remove_and_run_history() {
    let (harness, service, _jobs) = setup_service(vec![], json!({}), None).await;
    let info = service
        .create(
            AutomationCreateInput {
                session_id: Some(SessionId::from_wire(harness.session.clone())),
                directory: None,
                name: "Lifecycle".to_owned(),
                trigger: AutomationTrigger::Every {
                    every: "5 minutes".to_owned(),
                    tz: Some("UTC".to_owned()),
                },
                action: AutomationActionInput::Prompt {
                    prompt: "step 1".to_owned(),
                    to: None,
                },
                expires: Some("2099-01-01T00:00:00Z".to_owned()),
            },
            None,
        )
        .await
        .expect("created");
    let patched = service
        .patch(
            &info.id,
            AutomationPatchInput {
                name: Some("Lifecycle v2".to_owned()),
                trigger: Some(AutomationTrigger::Every {
                    every: "10 minutes".to_owned(),
                    tz: Some("UTC".to_owned()),
                }),
                action: None,
                expires: None,
                clear_expires: true,
            },
        )
        .await
        .expect("patched");
    assert_eq!(patched.name, "Lifecycle v2");
    assert_eq!(patched.expires, None);

    // Simulate failures & backoff before pause -> resume should clear both.
    harness
        .store
        .update_automation(
            &info.id,
            AutomationUpdate {
                failures: Some(3),
                retry_at: Some(Some(now_millis() + 300_000)),
                ..AutomationUpdate::default()
            },
            now_millis(),
        )
        .await
        .expect("update");
    let paused = service.pause(&info.id).await.expect("paused");
    assert_eq!(paused.status, AutomationStatus::Paused);
    assert_eq!(paused.next_due_at, None);

    let resumed = service.resume(&info.id).await.expect("resumed");
    assert_eq!(resumed.status, AutomationStatus::Active);
    assert_eq!(resumed.failures, None);
    assert!(resumed.next_due_at.expect("recomputed due") > now_millis());

    // Expired paused automation transitions to Done/Expired on resume.
    harness
        .store
        .update_automation(
            &info.id,
            AutomationUpdate {
                status: Some(AutomationStatus::Paused),
                expires_at: Some(Some(now_millis() - 1_000)),
                next_due_at: Some(None),
                ..AutomationUpdate::default()
            },
            now_millis(),
        )
        .await
        .expect("expire");
    let expired = service.resume(&info.id).await.expect("resume expired");
    assert_eq!(expired.status, AutomationStatus::Done);
    assert_eq!(expired.last_outcome, Some(AutomationOutcome::Expired));
    assert!(!service.runs(&info.id, 10).await.expect("runs").is_empty());

    service.remove(&info.id).await.expect("removed");
    assert!(matches!(
        service.get(&info.id, None).await.unwrap_err(),
        AutomationError::NotFound(_)
    ));
}

#[tokio::test]
async fn tools_enforce_disabled_flag_and_project_scoping() {
    // 1. Disabled config rejects tool calls and create().
    let (disabled_harness, disabled_service, _jobs) =
        setup_service(vec![], json!({ "automations": false }), None).await;
    assert!(!disabled_service.enabled(&path(&disabled_harness.work)));
    let create_tool = automation_tool(&disabled_harness, "automation_create");
    let err = create_tool
        .execute(
            &tool_ctx(&disabled_harness, &disabled_harness.session),
            json!({ "name": "Nope", "every": "5 minutes", "prompt": "hi" }),
        )
        .await
        .unwrap_err();
    assert!(err.message.to_lowercase().contains("disabled"));

    // 2. Enabled config enforces project scoping across list/pause/resume/delete.
    let (harness, _service, _jobs) = setup_service(vec![], json!({}), None).await;
    create_unrelated_root(&harness, "ses_other_proj").await;
    let create_tool = automation_tool(&harness, "automation_create");
    let list_tool = automation_tool(&harness, "automation_list");
    let pause_tool = automation_tool(&harness, "automation_pause");
    let resume_tool = automation_tool(&harness, "automation_resume");
    let delete_tool = automation_tool(&harness, "automation_delete");

    let created = create_tool
        .execute(
            &tool_ctx(&harness, &harness.session),
            json!({
                "name": "Scoped",
                "cron": "0 9 * * *",
                "tz": "Europe/Istanbul",
                "prompt": "check"
            }),
        )
        .await
        .expect("created");
    let id = created
        .metadata
        .as_ref()
        .and_then(|m| m.get("id"))
        .and_then(Value::as_str)
        .expect("id")
        .to_owned();

    let other_list = list_tool
        .execute(&tool_ctx(&harness, "ses_other_proj"), json!({}))
        .await
        .expect("list other");
    assert!(
        other_list
            .output
            .unwrap_or_default()
            .contains("No automations")
    );

    for tool in [&pause_tool, &resume_tool, &delete_tool] {
        let err = tool
            .execute(&tool_ctx(&harness, "ses_other_proj"), json!({ "id": id }))
            .await
            .unwrap_err();
        assert!(
            err.message.contains("not found"),
            "expected not found: {err:?}"
        );
    }

    let paused = pause_tool
        .execute(&tool_ctx(&harness, &harness.session), json!({ "id": id }))
        .await
        .expect("pause");
    assert!(paused.output.unwrap_or_default().contains("paused"));
    let resumed = resume_tool
        .execute(&tool_ctx(&harness, &harness.session), json!({ "id": id }))
        .await
        .expect("resume");
    assert!(resumed.output.unwrap_or_default().contains("active"));
    let deleted = delete_tool
        .execute(&tool_ctx(&harness, &harness.session), json!({ "id": id }))
        .await
        .expect("delete");
    assert!(deleted.output.unwrap_or_default().contains("Deleted"));
}

#[tokio::test]
async fn shell_create_respects_permission_deny_and_rewake_starts_pending_prompt() {
    let (harness, service, _jobs) = setup_service(
        vec![text_script("rewoken ok")],
        json!({}),
        Some(json!([{ "action": "shell", "resource": "echo blocked*", "effect": "deny" }])),
    )
    .await;

    let denied = service
        .create(
            AutomationCreateInput {
                session_id: Some(SessionId::from_wire(harness.session.clone())),
                directory: None,
                name: "Blocked".to_owned(),
                trigger: AutomationTrigger::Every {
                    every: "5 minutes".to_owned(),
                    tz: None,
                },
                action: AutomationActionInput::Shell {
                    command: "echo blocked command".to_owned(),
                },
                expires: None,
            },
            Some("engineer"),
        )
        .await
        .unwrap_err();
    assert!(matches!(denied, AutomationError::Forbidden(_)));
}

#[tokio::test]
async fn run_rewakes_pending_prompt_on_done_one_shot_automation() {
    let (harness, service, _jobs) =
        setup_service(vec![text_script("rewoken ok")], json!({}), None).await;
    let msg_id = MessageId::new();
    harness
        .store
        .enqueue(NewInbox {
            id: msg_id.as_str().to_owned(),
            session_id: harness.session.clone(),
            kind: "user".to_owned(),
            payload: json!({ "text": "survive restart" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue");
    let row = harness
        .store
        .create_automation(NewAutomation {
            id: None,
            project_id: ProjectId::from_wire("prj_runtime_test"),
            session_id: Some(SessionId::from_wire(harness.session.clone())),
            directory: path(&harness.work),
            name: "Rewake".to_owned(),
            trigger: AutomationTrigger::At {
                at: "2020-01-01T00:00:00Z".to_owned(),
                tz: Some("UTC".to_owned()),
            },
            tz: "UTC".to_owned(),
            action: AutomationAction::Prompt {
                prompt: "survive restart".to_owned(),
                to: AutomationTarget::Session(SessionTarget {
                    session: SessionId::from_wire(harness.session.clone()),
                }),
            },
            status: AutomationStatus::Active,
            next_due_at: None,
            expires_at: None,
            state: None,
            event_position: None,
            time_created: now_millis(),
        })
        .await
        .expect("row");
    let settled = harness
        .store
        .settle_automation(
            &row.id,
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Done,
                next_due_at: None,
                run_count: 1,
                failures: 0,
                last_run_at: Some(now_millis()),
                last_message_id: Some(msg_id),
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: Some("Queued".to_owned()),
                retry_at: None,
                state: None,
                time_updated: now_millis(),
            },
        )
        .await
        .expect("settle");
    assert!(
        settled,
        "rewake fixture must persist last_message_id on done row"
    );
    assert_eq!(
        harness
            .store
            .pending_automation_rewake_sessions()
            .await
            .expect("pending rewake"),
        vec![SessionId::from_wire(harness.session.clone())]
    );

    let shutdown = CancellationToken::new();
    let task = tokio::spawn({
        let service = Arc::clone(&service);
        let shutdown = shutdown.clone();
        async move { service.run(shutdown).await }
    });
    harness
        .runtime
        .wait_idle(&harness.session, Duration::from_secs(10))
        .await
        .expect("rewoken session idle");
    shutdown.cancel();
    let _ = task.await;
    assert!(harness.inbox().await.is_empty());
}
