use std::sync::Arc;
use std::sync::atomic::Ordering;

use escape_observer::{
    HostFlag, ObserverConfig, ObserverEngine, ObserverNotice, ObserverRun, StripState, TreeRow,
};

use super::helpers::{
    FailingExecutor, FakeClock, RecordingNotifier, ScriptedModel, harness, notify_repair, nudge,
    repair_of, retry_repair, strip, tree,
};

// ---------------------------------------------------------------------------
// Regressions from session ses_e4e727e0bffdL4Id0eSw2qUdSM
// ---------------------------------------------------------------------------

#[tokio::test]
async fn an_overdue_strip_wakes_the_observer_once_per_backoff() {
    let cfg = ObserverConfig {
        min_interval_ms: 2_000,
        max_calls_per_min: 100,
        ..ObserverConfig::default()
    };
    let none = r#"{"action":"none","reason":"still working"}"#.to_owned();
    let h = harness(cfg, vec![Ok(none.clone()), Ok(none)]);
    // A foreground subagent: intervene after 602 s.
    h.engine.observe_start(strip("tc_1", 0, 602));
    h.clock.set(602_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    // Before the fix every tick after `min_interval_ms` called the model again
    // for as long as the subagent ran (hundreds of calls). After Wave 2 the
    // overdue snooze is capped at 120 s so long-expectation tools still get
    // re-checked instead of staying muted for 10–60 min.
    for second in 1..120 {
        h.clock.set(602_000 + second * 1_000);
        assert!(
            h.engine.tick("ses_root", tree(), None).await.is_none(),
            "tick {second}s after the evaluation re-woke the observer"
        );
    }
    assert_eq!(h.model.calls(), 1);
    h.clock.set(602_000 + 120_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    assert_eq!(
        h.model.calls(),
        2,
        "the strip is re-checked after its capped backoff"
    );
}

#[tokio::test]
async fn an_escalated_root_goes_quiet_on_ticks() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_repairs_per_10min: 1,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(retry_repair()), Ok(retry_repair())]);
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.engine
        .observe_settle("tc_1", StripState::Error, Some("exit 1"));
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionFailed);
    h.clock.set(1_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Escalated { .. })
    ));
    // A pending wake survived escalation before the fix, so every 1 s tick
    // produced another `Escalated` run (16 562 observation rows in the field).
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionFailed);
    for second in 2..120 {
        h.clock.set(second * 1_000);
        assert!(
            h.engine.tick("ses_root", tree(), None).await.is_none(),
            "escalated tick at {second}s must stay silent"
        );
    }
}

#[tokio::test]
async fn escalation_expires_with_the_repair_window() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_repairs_per_10min: 1,
        ..ObserverConfig::default()
    };
    let window = cfg.budget_window_ms;
    let h = harness(
        cfg,
        vec![Ok(retry_repair()), Ok(retry_repair()), Ok(retry_repair())],
    );
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.engine
        .observe_settle("tc_1", StripState::Error, Some("exit 1"));
    h.engine.check_now("ses_root", tree(), None).await;
    h.clock.set(1_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Escalated { .. })
    ));
    h.clock.set(window + 1_000);
    assert!(!h.engine.budget("ses_root").exhausted);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));
}

#[tokio::test]
async fn one_exhausted_target_does_not_escalate_the_root() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_repairs_per_10min: 10,
        max_repairs_per_target_10min: 1,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(retry_repair()), Ok(retry_repair())]);
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.engine
        .observe_settle("tc_1", StripState::Error, Some("exit 1"));
    h.engine.check_now("ses_root", tree(), None).await;
    h.clock.set(1_000);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Rejected { .. })),
        "got {run:?}"
    );
    assert!(
        !h.notifier
            .notices()
            .iter()
            .any(|notice| matches!(notice, ObserverNotice::Escalated { .. }))
    );
    let budget = h.engine.budget("ses_root");
    assert_eq!(budget.root_used, 1);
    assert_eq!(budget.root_limit, 10);
    assert!(
        !budget.exhausted,
        "one capped target must not mark root budget exhausted"
    );
    assert!(
        budget.target_exhausted,
        "target_exhausted must still report the capped target"
    );
    assert!(budget.next_reset_ms.is_some());

    let reset = h.engine.reset_budget("ses_root");
    assert_eq!(reset.root_used, 0);
    assert!(!reset.exhausted);
    assert!(!reset.target_exhausted);
    assert!(reset.next_reset_ms.is_none());
}

#[tokio::test]
async fn a_failed_repair_does_not_consume_the_budget() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_repairs_per_10min: 2,
        max_repairs_per_target_10min: 2,
        ..ObserverConfig::default()
    };
    let clock = Arc::new(FakeClock::default());
    let model = Arc::new(ScriptedModel::new(vec![
        Ok(notify_repair()),
        Ok(notify_repair()),
        Ok(notify_repair()),
    ]));
    let executor = Arc::new(FailingExecutor::default());
    let notifier = Arc::new(RecordingNotifier::default());
    let engine = ObserverEngine::new(cfg, clock.clone(), model, executor.clone(), notifier);
    engine.observe_start(strip("tc_1", 0, 10));
    for second in 0..3 {
        clock.set(20_000 + second * 1_000);
        let run = engine.check_now("ses_root", tree(), None).await;
        assert!(
            matches!(run, Some(ObserverRun::Unavailable { .. })),
            "got {run:?}"
        );
    }
    assert_eq!(executor.calls.load(Ordering::SeqCst), 3);
    let budget = engine.budget("ses_root");
    assert_eq!(budget.root_used, 0);
    assert!(!budget.exhausted);
}

#[tokio::test]
async fn subagent_strip_is_not_overdue_while_child_session_is_busy() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    let mut subagent_strip = strip("tc_sub", 0, 10);
    subagent_strip.tool = "subagent".to_owned();
    h.engine.observe_start(subagent_strip);

    h.clock.set(30_000);
    let busy_tree = vec![
        TreeRow {
            sid: "ses_root".to_owned(),
            parent: None,
            agent: "build".to_owned(),
            state: "busy".to_owned(),
            depth: 0,
            idle_reason: None,
        },
        TreeRow {
            sid: "ses_child".to_owned(),
            parent: Some("ses_root".to_owned()),
            agent: "general".to_owned(),
            state: "busy".to_owned(),
            depth: 1,
            idle_reason: None,
        },
    ];
    assert!(
        h.engine.tick("ses_root", busy_tree, None).await.is_none(),
        "parent subagent strip must not wake observer while child session is busy"
    );
    assert_eq!(h.model.calls(), 0);
}

#[tokio::test]
async fn roster_strip_is_not_overdue_while_child_session_is_busy() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    let mut roster_strip = strip("tc_roster", 0, 302);
    roster_strip.tool = "roster".to_owned();
    h.engine.observe_start(roster_strip);

    h.clock.set(30_000);
    let busy_tree = vec![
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
            state: "busy".to_owned(),
            depth: 1,
            idle_reason: None,
        },
    ];
    assert!(
        h.engine.tick("ses_root", busy_tree, None).await.is_none(),
        "roster wait must not wake the observer while a direct child is busy"
    );
    assert_eq!(h.model.calls(), 0);
}

#[tokio::test]
async fn roster_strip_without_a_busy_child_still_becomes_overdue() {
    // The repair must name the strip this test actually opened: `tc_roster`.
    // Targeting `tc_1` made the engine reject the verdict as an unknown tool
    // call, which looked like a wake bug but was a fixture mismatch.
    let h = harness(
        ObserverConfig::default(),
        vec![Ok(repair_of("notify", "tc_roster"))],
    );
    let mut roster_strip = strip("tc_roster", 0, 302);
    roster_strip.tool = "roster".to_owned();
    h.engine.observe_start(roster_strip);

    // No child row at all: the strip is genuinely past its derived deadline.
    h.clock.set(302_000);
    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Repair { .. })),
        "a roster strip with no busy child must become overdue at its deadline, got {run:?}"
    );
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn restart_subagent_on_the_root_session_is_rejected() {
    let root_restart = r#"{"action":"repair","target":"ses_root","reason":"root stalled",
        "repair":{"kind":"restart_subagent","args":{}}}"#
        .to_owned();
    let h = harness(ObserverConfig::default(), vec![Ok(root_restart)]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(20_000);

    let run = h.engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Rejected { .. })),
        "root restart_subagent must be rejected by validation, got {run:?}"
    );
    assert!(h.executor.calls.lock().expect("executor").is_empty());
    assert_eq!(
        h.engine.budget("ses_root").root_used,
        0,
        "a validation rejection reserves no budget"
    );
}

#[tokio::test]
async fn cancel_tool_accepts_session_id_of_running_strip() {
    let verdict = serde_json::json!({
        "action": "repair",
        "target": "ses_root",
        "reason": "the running tool is wedged",
        "repair": { "kind": "cancel_tool" }
    })
    .to_string();
    let h = harness(
        ObserverConfig::default(),
        vec![Ok(notify_repair()), Ok(verdict)],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));
    // First a non-destructive ladder attempt, then a destructive repair after
    // the hard no-progress window (2 x intervene_s = 20 s).
    h.clock.set(10_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));
    h.clock.set(20_000);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Repair { .. })),
        "got {run:?}"
    );
    assert_eq!(h.executor.calls.lock().expect("executor").len(), 2);
}

#[tokio::test]
async fn child_user_interrupt_does_not_stop_root_observer() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine.observe_start(strip("tc_root", 0, 10));
    h.clock.set(10_000);

    let tree_with_stopped_child = vec![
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
            state: "interrupted".to_owned(),
            depth: 1,
            idle_reason: Some("user".to_owned()),
        },
    ];
    let run = h
        .engine
        .tick("ses_root", tree_with_stopped_child, None)
        .await;
    assert!(
        matches!(run, Some(ObserverRun::Verdict { .. })),
        "stopped child must not disable root observer, got {run:?}"
    );
}

#[tokio::test]
async fn child_waiting_permission_protects_parent_strip_and_wall_jumps_ignore_cooldowns() {
    let cfg = ObserverConfig {
        min_interval_ms: 5_000,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(nudge()), Ok(nudge())]);
    let mut subagent_strip = strip("tc_sub", 0, 10);
    subagent_strip.tool = "subagent".to_owned();
    h.engine.observe_start(subagent_strip);

    h.clock.set(30_000);
    let waiting_tree = vec![
        TreeRow {
            sid: "ses_root".to_owned(),
            parent: None,
            agent: "engineer".to_owned(),
            state: "waiting_permission".to_owned(),
            depth: 0,
            idle_reason: None,
        },
        TreeRow {
            sid: "ses_child".to_owned(),
            parent: Some("ses_root".to_owned()),
            agent: "general".to_owned(),
            state: "waiting_permission".to_owned(),
            depth: 1,
            idle_reason: None,
        },
    ];
    assert!(
        h.engine
            .tick("ses_root", waiting_tree.clone(), None)
            .await
            .is_none(),
        "parent strip must not be overdue while child is waiting_permission"
    );

    // Forced check runs once, then forward wall jump without mono advance still coalesces.
    assert!(matches!(
        h.engine
            .check_now("ses_root", waiting_tree.clone(), None)
            .await,
        Some(ObserverRun::Verdict { .. })
    ));
    h.clock.set_wall(30_000 + 60_000);
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionFailed);
    assert!(matches!(
        h.engine.tick("ses_root", waiting_tree, None).await,
        Some(ObserverRun::Skipped {
            reason: escape_observer::SkipReason::Coalesced
        })
    ));
}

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
