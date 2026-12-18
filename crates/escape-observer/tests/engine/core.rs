use escape_observer::{
    BudgetState, GoalSnapshot, HostFlag, ObserverConfig, ObserverError, ObserverNotice,
    ObserverRun, RepairKind, RootContext, SkipReason, StripState,
};

use super::helpers::{harness, nudge, retry_repair, strip, tree};

#[tokio::test]
async fn nudge_only_after_intervene_deadline() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine.set_root_context(
        "ses_root",
        RootContext {
            model: Some("anthropic/claude-sonnet-4-5".to_owned()),
            step: 3,
            ..RootContext::default()
        },
    );
    h.engine.observe_start(strip("tc_1", 0, 150));
    h.clock.set(149_999);

    assert!(h.engine.tick("ses_root", tree(), None).await.is_none());
    assert_eq!(h.model.calls(), 0, "no call before the deadline");

    h.clock.set(150_000);
    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(matches!(run, Some(ObserverRun::Verdict { .. })));
    assert_eq!(h.model.calls(), 1);
    let input = h.model.last_input().expect("rendered input");
    assert!(input.contains("\"model\":\"anthropic/claude-sonnet-4-5\""));
    assert!(input.contains("\"step\":3"));
    assert!(matches!(
        h.notifier.notices().as_slice(),
        [ObserverNotice::Nudged { .. }]
    ));
}

#[tokio::test]
async fn no_call_when_everything_is_on_schedule() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine.observe_start(strip("tc_1", 0, 600));
    h.clock.set(10_000);

    assert!(h.engine.tick("ses_root", tree(), None).await.is_none());
    assert_eq!(h.model.calls(), 0);
    assert!(h.notifier.notices().is_empty());
}

#[tokio::test]
async fn coalesces_and_rate_limits_instead_of_calling() {
    let cfg = ObserverConfig {
        min_interval_ms: 2_000,
        max_calls_per_min: 12,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(nudge()), Ok(nudge())]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(10_000);

    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    assert_eq!(h.model.calls(), 1);

    // A new wake (here an execution failure) inside `min_interval_ms` is
    // coalesced and served once the interval passes; the already-evaluated
    // overdue strip alone does not re-wake.
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionFailed);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Skipped {
            reason: SkipReason::Coalesced
        })
    ));
    assert_eq!(h.model.calls(), 1, "coalesced tick must not call the model");

    h.clock.set(12_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    assert_eq!(h.model.calls(), 2);
}

#[tokio::test]
async fn per_minute_rate_limit_returns_skipped() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_calls_per_min: 1,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(nudge()), Ok(nudge())]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(10_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    h.clock.set(11_000);
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionFailed);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Skipped {
            reason: SkipReason::RateLimited
        })
    ));
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn repair_budget_exhaustion_escalates() {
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
    assert_eq!(h.executor.calls.lock().expect("executor").len(), 1);

    h.clock.set(3_000);
    let run = h
        .engine
        .check_now("ses_root", tree(), None)
        .await
        .expect("escalated run");
    assert!(matches!(run, ObserverRun::Escalated { .. }));
    assert_eq!(
        h.executor.calls.lock().expect("executor").len(),
        1,
        "no repair after escalation"
    );
    assert!(
        h.notifier
            .notices()
            .iter()
            .any(|notice| matches!(notice, ObserverNotice::Escalated { .. }))
    );
    let budget: BudgetState = h.engine.budget("ses_root");
    assert!(budget.exhausted);
    assert_eq!(budget.root_used, 1);

    h.clock.set(6_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Escalated { .. })
    ));
    assert_eq!(h.executor.calls.lock().expect("executor").len(), 1);
}

#[tokio::test]
async fn retry_of_non_idempotent_tool_is_rejected() {
    let h = harness(ObserverConfig::default(), vec![Ok(retry_repair())]);
    let mut failing = strip("tc_1", 0, 60);
    failing.retryable = false;
    h.engine.observe_start(failing);
    h.engine
        .observe_settle("tc_1", StripState::Error, Some("exit 1"));

    let run = h.engine.check_now("ses_root", tree(), None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(reason.contains("not idempotent"));
        }
        other => panic!("expected rejection, got {other:?}"),
    }
    assert!(h.executor.calls.lock().expect("executor").is_empty());
}

#[tokio::test]
async fn notifier_receives_repaired_notice() {
    let h = harness(ObserverConfig::default(), vec![Ok(retry_repair())]);
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.engine
        .observe_settle("tc_1", StripState::Error, Some("exit 1"));
    h.engine.check_now("ses_root", tree(), None).await;

    let notices = h.notifier.notices();
    let repaired = notices
        .iter()
        .find_map(|notice| match notice {
            ObserverNotice::Repaired {
                target,
                kind,
                attempt,
                budget_left,
                ..
            } => Some((target.clone(), *kind, *attempt, *budget_left)),
            _ => None,
        })
        .expect("repaired notice");
    assert_eq!(repaired, ("tc_1".to_owned(), RepairKind::RetryTool, 1, 4));
}

#[tokio::test]
async fn model_failure_fails_open() {
    let h = harness(
        ObserverConfig::default(),
        vec![Err(ObserverError::Model("provider unreachable".to_owned()))],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(10_000);

    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(matches!(run, Some(ObserverRun::Unavailable { .. })));
    assert!(h.executor.calls.lock().expect("executor").is_empty());
    assert!(
        h.notifier
            .notices()
            .iter()
            .any(|notice| matches!(notice, ObserverNotice::Unavailable { .. }))
    );
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn host_failure_flag_wakes_without_a_deadline() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine.observe_start(strip("tc_1", 0, 3_600));
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionFailed);
    h.clock.set(500);

    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(matches!(run, Some(ObserverRun::Verdict { .. })));
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn stall_wakes_after_inactivity_while_busy() {
    let cfg = ObserverConfig {
        stall_seconds: 120,
        ..ObserverConfig::default()
    };
    let h = harness(cfg, vec![Ok(nudge())]);
    h.engine.note_host_event("ses_root", HostFlag::StepEvent);
    h.clock.set(119_000);
    assert!(h.engine.tick("ses_root", tree(), None).await.is_none());
    assert_eq!(h.model.calls(), 0);

    h.clock.set(120_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn goal_change_wakes_and_done_requires_recent_evidence() {
    let done = r#"{"action":"goal_done","target":"gol_1","reason":"criteria verified",
        "goal_evidence":["tc_1"]}"#;
    let h = harness(ObserverConfig::default(), vec![Ok(done.to_owned())]);
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.engine
        .observe_settle("tc_1", StripState::Ok, Some("4 tests passed"));
    let goal = GoalSnapshot {
        id: "gol_1".to_owned(),
        objective: "make tests pass".to_owned(),
        total: 1,
        ..GoalSnapshot::default()
    };
    h.clock.set(1_000);

    let run = h.engine.tick("ses_root", tree(), Some(goal)).await;
    assert!(matches!(run, Some(ObserverRun::Verdict { .. })));
    let notices = h.notifier.notices();
    let goal_notice = notices
        .iter()
        .find_map(|notice| match notice {
            ObserverNotice::Goal { status, .. } => Some(*status),
            _ => None,
        })
        .expect("goal notice");
    assert_eq!(goal_notice, escape_observer::GoalStatus::Done);

    // Once the goal is terminal (`Done`) and the tree is idle, subsequent ticks
    // must not re-wake the observer model.
    let mut done_goal = GoalSnapshot {
        id: "gol_1".to_owned(),
        objective: "make tests pass".to_owned(),
        total: 1,
        done: 1,
        status: escape_observer::GoalStatus::Done,
        rounds: 1,
        ..GoalSnapshot::default()
    };
    let mut idle_tree = tree();
    for row in &mut idle_tree {
        row.state = "idle".to_owned();
    }
    h.clock.set(60_000);
    assert!(
        h.engine
            .tick("ses_root", idle_tree, Some(done_goal.clone()))
            .await
            .is_none()
    );
    assert_eq!(h.model.calls(), 1);
    done_goal.rounds = 2;
    h.clock.set(120_000);
    assert!(
        h.engine
            .tick("ses_root", vec![], Some(done_goal))
            .await
            .is_none()
    );
    assert_eq!(h.model.calls(), 1);
}
