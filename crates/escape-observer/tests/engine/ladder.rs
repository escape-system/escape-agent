use escape_observer::{HostFlag, ObserverConfig, ObserverRun, RepairKind, StripState, TreeRow};

use super::helpers::{cancel_repair_of, harness, notify_repair, strip, tree};

fn ladder_cfg() -> ObserverConfig {
    ObserverConfig {
        min_interval_ms: 0,
        max_calls_per_min: 60,
        max_repairs_per_10min: 10,
        max_repairs_per_target_10min: 10,
        ..ObserverConfig::default()
    }
}

fn none_verdict() -> String {
    r#"{"action":"none","reason":"still working"}"#.to_owned()
}

#[tokio::test]
async fn destructive_first_is_rejected_even_after_the_hard_window() {
    let h = harness(ladder_cfg(), vec![Ok(cancel_repair_of("tc_1"))]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    // 2 x intervene_s = 20 s of silence, but no non-destructive attempt yet.
    h.clock.set(20_000);

    let run = h.engine.check_now("ses_root", tree(), None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(
                reason.contains("non-destructive"),
                "rejection must name the ladder precondition: {reason}"
            );
        }
        other => panic!("destructive-first repair must be rejected, got {other:?}"),
    }
    assert!(h.executor.calls.lock().expect("executor").is_empty());
    assert_eq!(h.engine.budget("ses_root").root_used, 0);
}

#[tokio::test]
async fn destructive_is_accepted_after_non_destructive_attempt_and_hard_window() {
    let h = harness(
        ladder_cfg(),
        vec![Ok(notify_repair()), Ok(cancel_repair_of("tc_1"))],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));

    h.clock.set(10_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));

    h.clock.set(20_000);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Repair { .. })),
        "notify + hard window must allow cancel_tool, got {run:?}"
    );
    let calls = h.executor.calls.lock().expect("executor");
    assert_eq!(calls.len(), 2);
    assert_eq!(
        calls[0].repair.as_ref().and_then(|repair| repair.kind),
        Some(RepairKind::Notify)
    );
    assert_eq!(
        calls[1].repair.as_ref().and_then(|repair| repair.kind),
        Some(RepairKind::CancelTool)
    );
}

#[tokio::test]
async fn destructive_is_rejected_inside_the_hard_window_after_notify() {
    let h = harness(
        ladder_cfg(),
        vec![Ok(notify_repair()), Ok(cancel_repair_of("tc_1"))],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));

    h.clock.set(10_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));

    h.clock.set(19_999);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(
                reason.contains("hard no-progress window"),
                "expected hard window rejection, got {reason}"
            );
        }
        other => panic!("expected rejection inside the hard window, got {other:?}"),
    }
    assert_eq!(h.executor.calls.lock().expect("executor").len(), 1);
}

#[tokio::test]
async fn progress_starts_a_new_ladder_epoch() {
    let h = harness(
        ladder_cfg(),
        vec![Ok(notify_repair()), Ok(cancel_repair_of("tc_1"))],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(10_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));

    // Progress resets both the silence timer and the recorded ladder attempt.
    h.clock.set(15_000);
    h.engine.note_progress("ses_root", Some("tc_1"));
    h.clock.set(25_000);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(
                reason.contains("hard no-progress window"),
                "silence since progress is only 10 s: {reason}"
            );
        }
        other => panic!("expected rejection after progress reset, got {other:?}"),
    }
}

#[tokio::test]
async fn expired_hard_deadline_allows_destructive_without_ladder_attempt() {
    let cfg = ObserverConfig {
        hard_deadline_s: 20,
        ..ladder_cfg()
    };
    let h = harness(cfg, vec![Ok(cancel_repair_of("tc_1"))]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    // 20 s of silence satisfies 2 x intervene_s and the configured deadline.
    h.clock.set(20_000);

    let run = h.engine.check_now("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Repair { .. })),
        "hard deadline expired must allow cancel_tool, got {run:?}"
    );
}

#[tokio::test]
async fn coordinator_with_active_child_rejects_parent_cancel() {
    let cfg = ObserverConfig {
        hard_deadline_s: 1,
        ..ladder_cfg()
    };
    let h = harness(cfg, vec![Ok(cancel_repair_of("tc_1"))]);
    h.engine.observe_start(strip("tc_1", 0, 1));
    let busy_tree = vec![
        TreeRow {
            sid: "ses_root".to_owned(),
            parent: None,
            agent: "organizer".to_owned(),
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
    h.clock.set(10_000);

    let run = h.engine.check_now("ses_root", busy_tree, None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(
                reason.contains("active child/descendant"),
                "expected active-child rejection, got {reason}"
            );
        }
        other => panic!("parent cancel with an active child must be rejected, got {other:?}"),
    }
    assert!(h.executor.calls.lock().expect("executor").is_empty());
}

#[tokio::test]
async fn duplicate_destructive_repairs_are_suppressed() {
    let cfg = ObserverConfig {
        hard_deadline_s: 1,
        ..ladder_cfg()
    };
    let h = harness(
        cfg,
        vec![Ok(cancel_repair_of("tc_1")), Ok(cancel_repair_of("tc_1"))],
    );
    h.engine.observe_start(strip("tc_1", 0, 1));
    h.clock.set(10_000);
    assert!(matches!(
        h.engine.check_now("ses_root", tree(), None).await,
        Some(ObserverRun::Repair { .. })
    ));

    h.clock.set(10_001);
    let run = h.engine.check_now("ses_root", tree(), None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(
                reason.contains("duplicate destructive"),
                "expected duplicate suppression, got {reason}"
            );
        }
        other => panic!("duplicate destructive repair must be suppressed, got {other:?}"),
    }
    assert_eq!(h.executor.calls.lock().expect("executor").len(), 1);
}

#[tokio::test]
async fn requeue_refuses_non_idempotent_tool() {
    let h = harness(
        ladder_cfg(),
        vec![Ok(
            r#"{"action":"repair","target":"tc_shell","reason":"requeue the stuck tool",
                "repair":{"kind":"requeue","args":{}}}"#
                .to_owned(),
        )],
    );
    let mut shell = strip("tc_shell", 0, 60);
    shell.retryable = false;
    h.engine.observe_start(shell);
    h.engine
        .observe_settle("tc_shell", StripState::Error, Some("exit 1"));

    let run = h.engine.check_now("ses_root", tree(), None).await;
    match run {
        Some(ObserverRun::Rejected { reason, .. }) => {
            assert!(
                reason.contains("not idempotent"),
                "requeue of a non-idempotent tool must be refused: {reason}"
            );
        }
        other => panic!("expected rejection, got {other:?}"),
    }
}

#[tokio::test]
async fn progressing_strip_is_not_overdue_past_intervene_deadline() {
    let cfg = ObserverConfig {
        stall_seconds: 120,
        ..ladder_cfg()
    };
    let h = harness(cfg, vec![Ok(none_verdict())]);
    h.engine.observe_start(strip("tc_1", 0, 10));

    h.clock.set(9_000);
    h.engine.note_progress("ses_root", Some("tc_1"));
    let progressed = h.engine.registry().strip("tc_1").expect("strip");
    assert_eq!(progressed.last_progress_ms, Some(9_000));

    h.clock.set(18_999);
    assert!(
        h.engine.tick("ses_root", tree(), None).await.is_none(),
        "progress resets the intervention deadline"
    );
    assert_eq!(h.model.calls(), 0);

    h.clock.set(19_000);
    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Verdict { .. })),
        "silence since progress reaches intervene_s, got {run:?}"
    );
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn silent_strip_becomes_overdue_at_intervene_deadline() {
    let h = harness(ladder_cfg(), vec![Ok(none_verdict())]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(9_999);
    assert!(h.engine.tick("ses_root", tree(), None).await.is_none());
    h.clock.set(10_000);
    assert!(matches!(
        h.engine.tick("ses_root", tree(), None).await,
        Some(ObserverRun::Verdict { .. })
    ));
}

#[tokio::test]
async fn progress_updates_global_stall_activity() {
    let cfg = ObserverConfig {
        stall_seconds: 120,
        ..ladder_cfg()
    };
    let h = harness(cfg, vec![Ok(none_verdict())]);
    h.engine.note_host_event("ses_root", HostFlag::StepEvent);

    h.clock.set(119_000);
    assert!(h.engine.tick("ses_root", tree(), None).await.is_none());

    h.engine.note_progress("ses_root", None);
    h.clock.set(238_999);
    assert!(
        h.engine.tick("ses_root", tree(), None).await.is_none(),
        "progress resets the global stall timer"
    );
    assert_eq!(h.model.calls(), 0);

    h.clock.set(239_000);
    assert!(
        matches!(
            h.engine.tick("ses_root", tree(), None).await,
            Some(ObserverRun::Verdict { .. })
        ),
        "120 s after progress the busy root is a stall"
    );
    assert_eq!(h.model.calls(), 1);
}
