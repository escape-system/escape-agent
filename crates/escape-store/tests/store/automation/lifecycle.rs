
#[tokio::test]
async fn automation_crud_filters_due_and_next_due_at() {
    let store = Store::open_memory().await.expect("memory store");

    let mut a1 = base_new("aut_1", "prj_a", "/dir/a", "first", 1_000);
    a1.session_id = Some(SessionId::from_wire("ses_a"));
    a1.next_due_at = Some(5_000);
    a1.expires_at = Some(99_000);
    a1.event_position = Some(AutomationEventPosition {
        agent: "general".to_owned(),
        cursor: Some("cur_1".to_owned()),
    });
    let created1 = store.create_automation(a1).await.expect("create a1");
    assert_eq!(
        created1.event_position,
        Some(AutomationEventPosition {
            agent: "general".to_owned(),
            cursor: Some("cur_1".to_owned()),
        })
    );
    let info1 = created1.to_info(Some(false));
    assert!(info1.failures.is_none());
    assert_eq!(info1.running, Some(false));

    let mut a2 = base_new("aut_2", "prj_a", "/dir/b", "backed off", 2_000);
    a2.next_due_at = Some(4_000);
    store.create_automation(a2).await.expect("create a2");
    // Push retry_at past next_due_at so a2 waits until 12_000.
    let updated2 = store
        .update_automation(
            &AutomationId::from_wire("aut_2"),
            AutomationUpdate {
                retry_at: Some(Some(12_000)),
                failures: Some(2),
                ..Default::default()
            },
            2_100,
        )
        .await
        .expect("update a2")
        .expect("exists");
    assert_eq!(updated2.retry_at, Some(12_000));
    assert_eq!(updated2.failures, 2);
    assert_eq!(updated2.to_info(None).failures, Some(2));

    // Paused and event (next_due_at = None) rows are ignored by due queries.
    let mut paused = base_new("aut_3", "prj_b", "/dir/a", "paused", 3_000);
    paused.status = AutomationStatus::Paused;
    paused.next_due_at = Some(1_000);
    store
        .create_automation(paused)
        .await
        .expect("create paused");

    let mut event = base_new("aut_4", "prj_b", "/dir/a", "event", 4_000);
    event.trigger = AutomationTrigger::Event {
        server: "gh".to_owned(),
        event: "push".to_owned(),
        args: None,
    };
    event.next_due_at = None;
    store.create_automation(event).await.expect("create event");

    // Filters and oldest-first ordering.
    let by_proj = store
        .list_automations(Some(&ProjectId::from_wire("prj_a")), None, None)
        .await
        .expect("by project");
    assert_eq!(
        by_proj.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["aut_1", "aut_2"]
    );
    let by_session = store
        .list_automations(None, Some(&SessionId::from_wire("ses_a")), None)
        .await
        .expect("by session");
    assert_eq!(by_session.len(), 1);
    assert_eq!(by_session[0].id.as_str(), "aut_1");
    let by_dir = store
        .list_automations(None, None, Some("/dir/a"))
        .await
        .expect("by dir");
    assert_eq!(
        by_dir.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["aut_1", "aut_3", "aut_4"]
    );

    // At 6_000, aut_1 is due while aut_2 is suppressed by retry_at = 12_000.
    let due = store.due_automations(6_000, 10).await.expect("due at 6000");
    assert_eq!(
        due.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
        vec!["aut_1"]
    );
    assert_eq!(
        store.next_automation_due_at(1_000).await.expect("next due"),
        Some(5_000)
    );

    // Pause aut_1; next wake time must jump to aut_2's retry_at (12_000).
    let cleared = store
        .update_automation(
            &AutomationId::from_wire("aut_1"),
            AutomationUpdate {
                status: Some(AutomationStatus::Paused),
                expires_at: Some(None),
                ..Default::default()
            },
            6_500,
        )
        .await
        .expect("clear")
        .expect("exists");
    assert_eq!(cleared.expires_at, None);
    assert_eq!(cleared.next_due_at, Some(5_000));
    assert_eq!(
        store
            .next_automation_due_at(6_500)
            .await
            .expect("next due after pause"),
        Some(12_000)
    );
    assert!(
        store
            .due_automations(11_999, 10)
            .await
            .expect("before retry")
            .is_empty()
    );
    assert_eq!(
        store
            .due_automations(12_000, 10)
            .await
            .expect("at retry")
            .iter()
            .map(|r| r.id.as_str())
            .collect::<Vec<_>>(),
        vec!["aut_2"]
    );
}

#[tokio::test]
async fn automation_settle_optimistic_concurrency_and_output_bounding() {
    let store = Store::open_memory().await.expect("memory store");
    let id = AutomationId::from_wire("aut_settle");
    store
        .create_automation(base_new("aut_settle", "prj_1", "/tmp", "settle", 1_000))
        .await
        .expect("create");

    let oversized = format!("{}-tail", "x".repeat(AUTOMATION_MAX_OUTPUT_BYTES + 100));
    let settled = store
        .settle_automation(
            &id,
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(120_000),
                run_count: 1,
                failures: 0,
                last_run_at: Some(61_000),
                last_message_id: Some(MessageId::from_wire("msg_1")),
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: Some(oversized),
                retry_at: None,
                state: Some(json!({ "cursor": 7 })),
                time_updated: 61_000,
            },
        )
        .await
        .expect("settle");
    assert!(settled);

    let after = store
        .get_automation(&id)
        .await
        .expect("get")
        .expect("exists");
    assert_eq!(after.run_count, 1);
    assert_eq!(after.state, Some(json!({ "cursor": 7 })));
    let out = after.last_output.expect("bounded output");
    assert!(out.len() <= AUTOMATION_MAX_OUTPUT_BYTES);
    assert!(out.ends_with("-tail"));

    // Stale expected_run_count is rejected.
    let stale = store
        .settle_automation(
            &id,
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(180_000),
                run_count: 2,
                failures: 0,
                last_run_at: Some(62_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 62_000,
            },
        )
        .await
        .expect("stale settle");
    assert!(!stale);

    // Pause, then confirm even_if_paused gating.
    store
        .update_automation(
            &id,
            AutomationUpdate {
                status: Some(AutomationStatus::Paused),
                ..Default::default()
            },
            63_000,
        )
        .await
        .expect("pause");
    let blocked = store
        .settle_automation(
            &id,
            1,
            false,
            AutomationSettle {
                status: AutomationStatus::Paused,
                next_due_at: None,
                run_count: 2,
                failures: 0,
                last_run_at: Some(64_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Skipped),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 64_000,
            },
        )
        .await
        .expect("blocked settle");
    assert!(!blocked);

    let allowed = store
        .settle_automation(
            &id,
            1,
            true,
            AutomationSettle {
                status: AutomationStatus::Done,
                next_due_at: None,
                run_count: 2,
                failures: 0,
                last_run_at: Some(65_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Expired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 65_000,
            },
        )
        .await
        .expect("allowed settle");
    assert!(allowed);

    // Once done, even_if_paused still rejects further settles.
    let after_done = store
        .settle_automation(
            &id,
            2,
            true,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(999_000),
                run_count: 3,
                failures: 0,
                last_run_at: Some(66_000),
                last_message_id: None,
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 66_000,
            },
        )
        .await
        .expect("after done");
    assert!(!after_done);
}

#[tokio::test]
async fn pending_rewake_sessions_joins_session_inbox_including_done_oneshot() {
    let store = Store::open_memory().await.expect("memory store");
    seed_session(&store, "ses_target").await;
    seed_session(&store, "ses_other").await;

    store
        .enqueue(NewInbox {
            id: "msg_queued".to_owned(),
            session_id: "ses_target".to_owned(),
            kind: "user".to_owned(),
            payload: json!({ "text": "wake up" }),
            delivery: Delivery::Queue,
        })
        .await
        .expect("enqueue");

    let mut one_shot = base_new("aut_once", "prj_1", "/tmp/one", "oneshot", 1_000);
    one_shot.session_id = Some(SessionId::from_wire("ses_other"));
    store.create_automation(one_shot).await.expect("create");
    assert!(
        store
            .settle_automation(
                &AutomationId::from_wire("aut_once"),
                0,
                false,
                AutomationSettle {
                    status: AutomationStatus::Done,
                    next_due_at: None,
                    run_count: 1,
                    failures: 0,
                    last_run_at: Some(2_000),
                    last_message_id: Some(MessageId::from_wire("msg_queued")),
                    last_outcome: Some(AutomationOutcome::Fired),
                    last_output: None,
                    retry_at: None,
                    state: None,
                    time_updated: 2_000,
                },
            )
            .await
            .expect("settle")
    );

    let ghost = base_new("aut_ghost", "prj_1", "/tmp/one", "ghost", 1_500);
    store.create_automation(ghost).await.expect("create ghost");
    store
        .settle_automation(
            &AutomationId::from_wire("aut_ghost"),
            0,
            false,
            AutomationSettle {
                status: AutomationStatus::Active,
                next_due_at: Some(9_000),
                run_count: 1,
                failures: 0,
                last_run_at: Some(2_500),
                last_message_id: Some(MessageId::from_wire("msg_missing")),
                last_outcome: Some(AutomationOutcome::Fired),
                last_output: None,
                retry_at: None,
                state: None,
                time_updated: 2_500,
            },
        )
        .await
        .expect("settle ghost");

    assert_eq!(
        store
            .pending_automation_rewake_sessions()
            .await
            .expect("rewake"),
        vec![SessionId::from_wire("ses_target")]
    );

    store
        .cancel_inbox("ses_target", "msg_queued")
        .await
        .expect("cancel");
    assert!(
        store
            .pending_automation_rewake_sessions()
            .await
            .expect("rewake after cancel")
            .is_empty()
    );
}

#[tokio::test]
async fn automation_runs_order_cap_output_bound_and_prune_beyond_100() {
    let store = Store::open_memory().await.expect("memory store");
    let id = AutomationId::from_wire("aut_runs");
    store
        .create_automation(base_new("aut_runs", "prj_1", "/tmp", "history", 1_000))
        .await
        .expect("create");

    for idx in 1..=120_i64 {
        let output = if idx == 120 {
            Some(format!(
                "{}-end",
                "y".repeat(AUTOMATION_MAX_OUTPUT_BYTES + 50)
            ))
        } else {
            Some(format!("run {idx}"))
        };
        store
            .record_automation_run(AutomationRunRecord {
                id: format!("run_{idx:03}"),
                automation_id: id.clone(),
                cause: AutomationRunCause::Scheduled,
                started_at: 10_000 + idx,
                finished_at: Some(10_050 + idx),
                duration_ms: Some(50),
                outcome: AutomationOutcome::Fired,
                output,
                session_id: None,
                message_id: None,
                job_id: None,
            })
            .await
            .expect("record");
    }

    let default_page = store.list_automation_runs(&id, 0).await.expect("default");
    assert_eq!(default_page.len(), 50);
    assert_eq!(default_page[0].id, "run_120");
    let newest_out = default_page[0].output.as_deref().expect("output");
    assert!(newest_out.len() <= AUTOMATION_MAX_OUTPUT_BYTES);
    assert!(newest_out.ends_with("-end"));

    let full = store.list_automation_runs(&id, 200).await.expect("clamped");
    assert_eq!(full.len(), 100);
    assert_eq!(full[0].id, "run_120");
    assert_eq!(full[99].id, "run_021");
}

fn checksums_without_0022(connection: &rusqlite::Connection) -> Vec<(String, String)> {
    let mut statement = connection
        .prepare("SELECT id, checksum FROM migration WHERE id != '0022_automation' ORDER BY id")
        .expect("prepare checksum probe");
    statement
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .expect("query checksums")
        .collect::<Result<Vec<_>, _>>()
        .expect("checksums")
}
