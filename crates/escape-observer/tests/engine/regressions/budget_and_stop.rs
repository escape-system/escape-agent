
#[tokio::test]
async fn ancestor_progress_protects_wait_strips_without_clearing_local_shell_snooze() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_calls_per_min: 100,
        ..ObserverConfig::default()
    };
    let h = harness(
        cfg,
        vec![Ok(
            r#"{"action":"none","reason":"still running"}"#.to_owned()
        )],
    );
    let mut wait_strip = strip("tc_wait", 0, 10);
    wait_strip.tool = "subagent".to_owned();
    let local_shell = strip("tc_shell", 0, 10);
    h.engine.observe_start(wait_strip);
    h.engine.observe_start(local_shell);

    h.clock.set(12_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    assert_eq!(h.model.calls(), 1);

    // Child progress propagates to root via `note_ancestor_progress`: it refreshes
    // wait-class strips (`subagent`) ONLY, leaving `tc_shell`'s progress and
    // overdue snooze completely untouched.
    h.clock.set(15_000);
    h.engine.note_ancestor_progress("ses_root");
    assert_eq!(
        h.engine
            .registry()
            .strip("tc_wait")
            .and_then(|s| s.last_progress_ms),
        Some(15_000)
    );
    assert!(
        h.engine
            .registry()
            .strip("tc_shell")
            .and_then(|s| s.last_progress_ms)
            .is_none(),
        "ancestor progress must not refresh local non-wait shell strips"
    );
    // Snooze on `tc_shell` must survive `note_ancestor_progress` (no immediate re-wake).
    h.clock.set(20_000);
    assert!(
        h.engine.tick("ses_root", tree(), None).await.is_none(),
        "ancestor progress must not clear overdue snooze on local shell strip"
    );
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn duplicate_notify_suppressed_and_target_budget_canonicalized() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_repairs_per_10min: 5,
        max_repairs_per_target_10min: 2,
        ..ObserverConfig::default()
    };
    let steer_session = repair_of("steer", "ses_root");
    let h = harness(
        cfg,
        vec![
            Ok(repair_of("notify", "tc_1")),
            Ok(repair_of("notify", "tc_1")),
            Ok(steer_session.clone()),
            Ok(repair_of("checkpoint", "tc_1")),
        ],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(15_000);

    // First notify on tc_1 applies and charges target `ses_root` once.
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));
    assert_eq!(h.engine.budget("ses_root").root_used, 1);

    // Second identical notify in the same progress epoch is suppressed without
    // consuming budget or calling executor.
    h.clock.set(16_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Rejected { .. })
    ));
    assert_eq!(h.engine.budget("ses_root").root_used, 1);
    assert_eq!(h.executor.calls.lock().expect("exec").len(), 1);

    // Next stage (`steer` targeting `ses_root`) shares the canonical target key
    // with `tc_1`, bringing `ses_root` to 2/2.
    h.clock.set(17_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));
    let budget = h.engine.budget("ses_root");
    assert_eq!(budget.root_used, 2);
    assert!(budget.target_exhausted);
    assert!(!budget.exhausted);

    // A third repair targeting `tc_1` must hit the canonical per-target cap (2/2)
    // instead of bypassing it under a separate `tc_1` key.
    h.clock.set(18_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Rejected { .. })
    ));
    assert_eq!(h.executor.calls.lock().expect("exec").len(), 2);
}

#[tokio::test]
async fn stale_refusal_releases_budget_without_charging() {
    struct StaleExecutor;
    impl escape_observer::RepairExecutor for StaleExecutor {
        fn apply<'a>(
            &'a self,
            _verdict: &'a escape_observer::ObserverVerdict,
        ) -> escape_observer::BoxFuture<
            'a,
            Result<escape_observer::RepairOutcome, escape_observer::ObserverError>,
        > {
            Box::pin(async {
                Ok(escape_observer::RepairOutcome {
                    applied: false,
                    detail: Some("[stale] tool call already settled".to_owned()),
                })
            })
        }
    }

    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_repairs_per_10min: 5,
        max_repairs_per_target_10min: 2,
        ..ObserverConfig::default()
    };
    let clock = Arc::new(FakeClock::default());
    let model = Arc::new(ScriptedModel::new(vec![Ok(repair_of("notify", "tc_1"))]));
    let notifier = Arc::new(RecordingNotifier::default());
    let engine = ObserverEngine::new(cfg, clock.clone(), model, Arc::new(StaleExecutor), notifier);
    engine.observe_start(strip("tc_1", 0, 10));
    clock.set(15_000);
    let run = engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Rejected { .. })),
        "stale refusal returns Rejected, got {run:?}"
    );
    let budget = engine.budget("ses_root");
    assert_eq!(budget.root_used, 0);
    assert!(!budget.target_exhausted);
    assert!(budget.targets.is_empty());
}

#[tokio::test]
async fn descendant_of_user_stopped_session_and_retrying_child_are_respected() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        stall_seconds: 10,
        ..ObserverConfig::default()
    };
    let h = harness(
        cfg,
        vec![Ok(repair_of("restart_subagent", "ses_grandchild"))],
    );
    let tree_stopped = vec![
        TreeRow {
            sid: "ses_root".to_owned(),
            parent: None,
            agent: "engineer".to_owned(),
            state: "busy".to_owned(),
            depth: 0,
            idle_reason: None,
        },
        TreeRow {
            sid: "ses_org".to_owned(),
            parent: Some("ses_root".to_owned()),
            agent: "organizer".to_owned(),
            state: "interrupted".to_owned(),
            depth: 1,
            idle_reason: Some("user".to_owned()),
        },
        TreeRow {
            sid: "ses_grandchild".to_owned(),
            parent: Some("ses_org".to_owned()),
            agent: "general".to_owned(),
            state: "failed".to_owned(),
            depth: 2,
            idle_reason: None,
        },
    ];
    h.clock.set(5_000);
    let run = h.engine.check_now("ses_root", tree_stopped, None).await;
    assert!(
        matches!(run, Some(ObserverRun::Rejected { .. })),
        "descendant of user-stopped session must be off-limits, got {run:?}"
    );
    assert!(h.executor.calls.lock().expect("exec").is_empty());

    // A `retrying` child protects its parent's wait strip and does not trigger a stall.
    let h2 = harness(
        ObserverConfig {
            min_interval_ms: 0,
            stall_seconds: 10,
            ..ObserverConfig::default()
        },
        vec![Ok(nudge())],
    );
    let mut wait_strip = strip("tc_wait", 0, 10);
    wait_strip.tool = "subagent".to_owned();
    h2.engine.observe_start(wait_strip);
    let retrying_tree = vec![
        TreeRow {
            sid: "ses_root".to_owned(),
            parent: None,
            agent: "engineer".to_owned(),
            state: "busy".to_owned(),
            depth: 0,
            idle_reason: None,
        },
        TreeRow {
            sid: "ses_child".to_owned(),
            parent: Some("ses_root".to_owned()),
            agent: "general".to_owned(),
            state: "retrying".to_owned(),
            depth: 1,
            idle_reason: Some("retry".to_owned()),
        },
    ];
    h2.clock.set(30_000);
    assert!(
        h2.engine
            .tick("ses_root", retrying_tree, None)
            .await
            .is_none(),
        "retrying child must protect parent wait strip and never fire stall"
    );
    assert_eq!(h2.model.calls(), 0);
}

#[tokio::test]
async fn compact_context_applies_without_prior_ladder_attempt() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(repair_of("compact_context", "ses_root"))]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(15_000);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Repair { .. })),
        "compact_context must not require a prior notify/steer attempt, got {run:?}"
    );
    assert_eq!(h.executor.calls.lock().expect("exec").len(), 1);
}
