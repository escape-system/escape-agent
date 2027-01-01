
#[tokio::test]
async fn step_dependent_fails_on_invalid_schedule_and_cascades() {
    let clock = TestClock::new(100_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let upstream = base_record("job_1", JobState::Held);
    let bad_sched = JobRecord {
        schedule: Some(JobScheduleSpec {
            cron: Some("not-a-cron".to_owned()),
            ..Default::default()
        }),
        depends_on: vec!["job_1".to_owned()],
        ..base_record(
            "job_2",
            JobState::WaitingDep {
                depends_on: vec!["job_1".to_owned()],
            },
        )
    };
    let downstream = JobRecord {
        depends_on: vec!["job_2".to_owned()],
        ..base_record(
            "job_3",
            JobState::WaitingDep {
                depends_on: vec!["job_2".to_owned()],
            },
        )
    };
    let svc = JobService::restore(
        JobConfig::default(),
        runner,
        events,
        clock,
        Arc::new(MemorySource(vec![upstream, bad_sched, downstream])),
    )
    .await
    .expect("restore");

    svc.release("job_1").await.expect("release");
    let j2 = svc
        .wait("job_2", Duration::from_secs(2))
        .await
        .expect("job_2 failed");
    assert!(matches!(j2.state, JobState::Failed { exit: -1, .. }));
    let j3 = svc
        .wait("job_3", Duration::from_secs(2))
        .await
        .expect("job_3 cascaded");
    assert!(matches!(j3.state, JobState::Failed { exit: -1, .. }));
}

#[tokio::test]
async fn validate_dependencies_and_restore_handle_merged_chains_held_deps_and_cycles() {
    let clock = TestClock::new(200_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());

    let records = vec![
        base_record(
            "job_1",
            JobState::Merged {
                target_id: "job_2".to_owned(),
            },
        ),
        base_record(
            "job_2",
            JobState::Merged {
                target_id: "job_3".to_owned(),
            },
        ),
        base_record("job_3", JobState::Succeeded { exit: 0 }),
        JobRecord {
            depends_on: vec!["job_1".to_owned()],
            ..base_record(
                "job_4",
                JobState::WaitingDep {
                    depends_on: vec!["job_1".to_owned()],
                },
            )
        },
        JobRecord {
            depends_on: vec!["job_1".to_owned()],
            ..base_record("job_5", JobState::Held)
        },
        base_record(
            "job_6",
            JobState::Merged {
                target_id: "job_7".to_owned(),
            },
        ),
        base_record(
            "job_7",
            JobState::Merged {
                target_id: "job_6".to_owned(),
            },
        ),
        JobRecord {
            depends_on: vec!["job_6".to_owned()],
            ..base_record(
                "job_8",
                JobState::WaitingDep {
                    depends_on: vec!["job_6".to_owned()],
                },
            )
        },
        base_record("job_9", JobState::Queued),
    ];

    let svc = JobService::restore(
        JobConfig::default(),
        runner,
        events,
        clock,
        Arc::new(MemorySource(records)),
    )
    .await
    .expect("restore");

    let j4 = svc
        .wait("job_4", Duration::from_secs(2))
        .await
        .expect("job_4");
    assert!(matches!(j4.state, JobState::Succeeded { exit: 0 }));

    let j9 = svc
        .wait("job_9", Duration::from_secs(2))
        .await
        .expect("job_9");
    assert!(matches!(j9.state, JobState::Succeeded { exit: 0 }));

    let j8 = svc.job("job_8").await.expect("job_8");
    assert!(matches!(j8.state, JobState::Failed { exit: -1, .. }));

    let _ = svc.clear_terminal(None).await;
    assert!(svc.job("job_1").await.is_some());
    assert!(svc.job("job_3").await.is_some());
    let released = svc.release("job_5").await.expect("release held job_5");
    assert!(matches!(released.state, JobState::Queued));

    let mut bad = new_cmd("echo bad");
    bad.depends_on = vec!["job_6".to_owned()];
    assert!(svc.enqueue("default".to_owned(), bad).await.is_err());
    assert!(svc.wait("job_6", Duration::from_secs(1)).await.is_err());
    assert!(svc.unsubscribe("job_6", "ses_1").await.is_err());
    svc.suppress_notification("job_6").await;
    svc.suppress_notification_for("job_6", "ses_1").await;
    assert!(!svc.is_job_suppressed_for("job_6", "ses_1").await);

    let mut ok_dep = new_cmd("echo ok-dep");
    ok_dep.depends_on = vec!["job_1".to_owned()];
    let ok_dep_id = svc.enqueue("default".to_owned(), ok_dep).await.expect("ok");
    let done = svc
        .wait(&ok_dep_id, Duration::from_secs(2))
        .await
        .expect("ok done");
    assert!(matches!(done.state, JobState::Succeeded { exit: 0 }));
}

#[tokio::test]
async fn timer_schedule_error_and_prompt_persist_before_fire() {
    let clock = TestClock::new(9_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());

    let overflow_prompt = JobRecord {
        kind: JobKind::Prompt,
        prompt: Some("ping".to_owned()),
        schedule: Some(JobScheduleSpec {
            every_ms: Some(u64::MAX),
            ..Default::default()
        }),
        ..base_record("job_1", JobState::Scheduled { run_at_ms: 10_000 })
    };
    let overflow_cmd = JobRecord {
        kind: JobKind::Command,
        command: "echo overflow-cmd".to_owned(),
        schedule: Some(JobScheduleSpec {
            every_ms: Some(u64::MAX),
            ..Default::default()
        }),
        ..base_record("job_2", JobState::Scheduled { run_at_ms: 10_000 })
    };
    let svc = JobService::restore(
        JobConfig::default(),
        runner,
        events.clone(),
        clock.clone(),
        Arc::new(MemorySource(vec![overflow_prompt, overflow_cmd])),
    )
    .await
    .expect("restore");

    clock.advance(1_000);
    assert_eq!(svc.tick_due().await, 2);
    let p = svc.job("job_1").await.expect("prompt");
    assert!(
        matches!(p.state, JobState::Failed { exit: -1, .. }),
        "expected Failed prompt on schedule error, got {:?}",
        p.state
    );
    let c = svc
        .wait("job_2", Duration::from_secs(2))
        .await
        .expect("cmd done");
    assert!(
        c.metadata
            .as_ref()
            .and_then(|m| m.get("scheduleError"))
            .is_some(),
        "command must record scheduleError metadata"
    );

    let order = events.order.lock().expect("order").clone();
    let sync_idx = order
        .iter()
        .position(|s| s == "persist_sync:job_1:failed")
        .expect("sync before prompt");
    let prompt_idx = order
        .iter()
        .position(|s| s == "prompt_due:job_1:1")
        .expect("prompt fired");
    assert!(sync_idx < prompt_idx, "{order:?}");

    events.fail_persist_sync.store(true, Ordering::SeqCst);
    let prompts_before = events.prompts.lock().expect("prompts").len();
    let mut held_prompt = new_cmd("");
    held_prompt.kind = JobKind::Prompt;
    held_prompt.prompt = Some("do not fire".to_owned());
    held_prompt.hold = true;
    let hp_id = svc
        .enqueue("prompt".to_owned(), held_prompt)
        .await
        .expect("held prompt");
    svc.release(&hp_id).await.expect("release prompt");
    assert_eq!(
        events.prompts.lock().expect("prompts").len(),
        prompts_before
    );
}

#[tokio::test]
async fn repeating_command_preserves_phase_across_queue_full_backoff() {
    let gate = BarrierRunner::new();
    let phase_clock = TestClock::new(10_000);
    let mut phase_cfg = JobConfig::default().with_lane("default", 1);
    phase_cfg.max_queue = 1;
    let phase_svc = JobService::new(
        phase_cfg,
        gate.clone(),
        Arc::new(RecordingEvents::default()),
        phase_clock.clone(),
    );
    let run_id = phase_svc
        .enqueue("default".to_owned(), new_cmd("echo run"))
        .await
        .expect("run");
    gate.wait_active(1).await;
    let occ_id = phase_svc
        .enqueue("default".to_owned(), new_cmd("echo occ"))
        .await
        .expect("occ");
    let repeat_id = phase_svc
        .enqueue(
            "default".to_owned(),
            NewJob {
                schedule: Some(JobScheduleSpec {
                    every_ms: Some(10_000),
                    max_runs: Some(2),
                    ..Default::default()
                }),
                ..new_cmd("echo phase")
            },
        )
        .await
        .expect("repeat");

    // Due at 20_000: QueueFull backs off to 21_000 while keeping anchor 20_000.
    phase_clock.advance(10_000);
    assert_eq!(phase_svc.tick_due().await, 0);
    assert!(matches!(
        phase_svc.job(&repeat_id).await.expect("backed off").state,
        JobState::Scheduled { run_at_ms: 21_000 }
    ));

    // Finish first job and wait for occupant to enter Running so queue slot is free.
    gate.release_n(1);
    let _ = phase_svc
        .wait(&run_id, Duration::from_secs(2))
        .await
        .expect("run done");
    tokio::time::timeout(Duration::from_secs(2), async {
        while !matches!(
            phase_svc.job(&occ_id).await.expect("occ").state,
            JobState::Running
        ) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("occ running");

    // Fire at 21_000: next repeat must stay aligned to 30_000, not 31_000.
    phase_clock.advance(1_000);
    assert_eq!(phase_svc.tick_due().await, 1);
    let next_job = phase_svc
        .jobs(None, true)
        .await
        .into_iter()
        .find(|j| j.id != repeat_id && matches!(j.state, JobState::Scheduled { .. }))
        .expect("next repeat");
    assert!(
        matches!(next_job.state, JobState::Scheduled { run_at_ms: 30_000 }),
        "expected phase-aligned 30_000, got {:?}",
        next_job.state
    );
    gate.release_n(2);
}

#[tokio::test]
async fn unsubscribe_shifts_notify_silently_jobs_for_sessions_avoids_cap_and_token_survives_cancel()
{
    let clock = TestClock::new(10_000);
    let runner = Arc::new(RecordingRunner::default());
    let events = Arc::new(RecordingEvents::default());
    let svc = JobService::new(JobConfig::default(), runner, events.clone(), clock);

    let mut s1 = new_cmd("echo a");
    s1.hold = true;
    s1.owner_session = Some("ses_a".to_owned());
    s1.notify_session_id = Some("ses_a".to_owned());
    let id1 = svc.enqueue("default".to_owned(), s1).await.expect("s1");
    let mut s2 = new_cmd("echo b");
    s2.hold = true;
    s2.owner_session = Some("ses_b".to_owned());
    s2.notify_session_id = Some("ses_b".to_owned());
    let id2 = svc.enqueue("default".to_owned(), s2).await.expect("s2");
    let merged = svc
        .merge_jobs(MergeRequest {
            job_ids: vec![id1, id2],
            command: None,
            separator: None,
            priority: None,
            owner_session: None,
            label: None,
            hold: true,
        })
        .await
        .expect("merge");
    let mut watch = svc.watch(&merged.id).await.expect("watch");
    let changed_before = events.changed.lock().expect("changed").len();
    let silent_before = events.silent.lock().expect("silent").len();
    assert!(svc.unsubscribe(&merged.id, "ses_a").await.expect("unsub"));
    let updated = watch.changed().await.expect("watch update");
    assert_eq!(updated.notify_session_id.as_deref(), Some("ses_b"));
    assert_eq!(
        events.changed.lock().expect("changed").len(),
        changed_before
    );
    assert_eq!(
        events.silent.lock().expect("silent").len(),
        silent_before + 1
    );

    let mut c_job = new_cmd("echo cancel-me");
    c_job.hold = true;
    let c_id = svc
        .enqueue("default".to_owned(), c_job)
        .await
        .expect("c_job");
    assert!(svc.cancel(&c_id).await.expect("cancel"));
    let tok = svc
        .cancellation_token(&c_id)
        .await
        .expect("token stays reachable");
    assert!(tok.is_cancelled());

    let mut target = new_cmd("echo target");
    target.owner_session = Some("ses_target".to_owned());
    target.notify_session_id = Some("ses_target".to_owned());
    let target_id = svc
        .enqueue("default".to_owned(), target)
        .await
        .expect("target");
    let _ = svc
        .wait(&target_id, Duration::from_secs(2))
        .await
        .expect("target done");
    for i in 0..55 {
        let mut noise = new_cmd(&format!("echo noise-{i}"));
        noise.owner_session = Some("ses_other".to_owned());
        noise.notify_session_id = Some("ses_other".to_owned());
        let nid = svc
            .enqueue("default".to_owned(), noise)
            .await
            .expect("noise");
        let _ = svc
            .wait(&nid, Duration::from_secs(2))
            .await
            .expect("noise done");
    }
    let session_jobs = svc
        .jobs_for_sessions(&["ses_target".to_owned()], true)
        .await;
    assert_eq!(session_jobs.len(), 1);
    assert_eq!(session_jobs[0].id, target_id);
}
