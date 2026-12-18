use escape_observer::{HostFlag, ObserverConfig, ObserverRun};

use super::helpers::{harness, nudge, repost_repair, strip, tree, tree_with};

// ---------------------------------------------------------------------------
// User stop is terminal (docs/08 §5)
// ---------------------------------------------------------------------------

#[tokio::test]
async fn user_stopped_root_does_not_wake_the_observer() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    // An overdue strip plus a pending wake: without the guard both the timer
    // tick and the forced check would call the model.
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionInterrupted);
    h.clock.set(1_000_000);
    // The strip opened at mono 0 with a 10 s window, so it is long overdue:
    // `earliest_deadline` is `now_wall + remaining_mono` = now, not the old
    // wall-clock `started_ms + intervene_s`.
    assert_eq!(h.engine.earliest_deadline("ses_root"), Some(1_000_000));

    let stopped = tree_with("interrupted", Some("user"));
    assert!(
        h.engine
            .tick("ses_root", stopped.clone(), None)
            .await
            .is_none(),
        "a timer tick must not wake a user-stopped root"
    );
    assert_eq!(h.model.calls(), 0);

    assert!(
        h.engine
            .check_now("ses_root", stopped, None)
            .await
            .is_none(),
        "a forced check must not re-raise a user-stopped root"
    );
    assert_eq!(h.model.calls(), 0);
    assert!(h.executor.calls.lock().expect("executor").is_empty());
    assert!(h.notifier.notices().is_empty());
}

#[tokio::test]
async fn a_non_user_interrupt_still_wakes() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionInterrupted);
    h.clock.set(500);

    let run = h
        .engine
        .tick("ses_root", tree_with("interrupted", Some("shutdown")), None)
        .await;
    assert!(
        matches!(run, Some(ObserverRun::Verdict { .. })),
        "a shutdown interrupt must still wake, got {run:?}"
    );
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn repost_is_rejected_for_a_user_stopped_target() {
    let h = harness(
        ObserverConfig::default(),
        vec![Ok(repost_repair("ses_root"))],
    );
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.clock.set(30_000);

    let run = h
        .engine
        .tick("ses_root", tree_with("interrupted", Some("user")), None)
        .await;
    // The run-level guard fires before the verdict is requested, so the
    // rejection is observable as "no model call, no repair, no notice" rather
    // than as `ObserverRun::Rejected`.
    assert!(
        run.is_none(),
        "a repost verdict must never be requested for a stopped root, got {run:?}"
    );
    assert_eq!(h.model.calls(), 0);
    assert!(
        h.model.last_input().is_none(),
        "the repost verdict must never even be requested"
    );
    assert!(
        h.executor.calls.lock().expect("executor").is_empty(),
        "no repost may reach the executor"
    );
    assert!(h.notifier.notices().is_empty());
}

#[tokio::test]
async fn the_guard_lifts_after_a_new_execution() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine.observe_start(strip("tc_1", 0, 10));
    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionInterruptedByUser);
    h.clock.set(30_000);
    assert!(
        h.engine
            .tick("ses_root", tree_with("interrupted", Some("user")), None)
            .await
            .is_none()
    );
    assert_eq!(h.model.calls(), 0);

    h.engine
        .note_host_event("ses_root", HostFlag::ExecutionStarted);
    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Verdict { .. })),
        "a new execution lifts the guard, got {run:?}"
    );
    assert_eq!(h.model.calls(), 1);
}

// ---------------------------------------------------------------------------
// T8: deadlines and snooze run on the monotonic clock
// ---------------------------------------------------------------------------

#[tokio::test]
async fn a_forward_wall_jump_does_not_make_every_strip_overdue() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    // A ten-minute window, one second of real time elapsed.
    h.engine.observe_start(strip("tc_1", 0, 600));
    h.clock.set(1_000);

    // An hour of NTP correction forwards while no real time passes. The old
    // wall-clock arithmetic saw 3601 s of age and fired every strip at once.
    h.clock.set_wall(1_000 + 3_600_000);

    assert!(
        h.engine.tick("ses_root", tree(), None).await.is_none(),
        "a forward wall jump must not fire the intervention deadline"
    );
    assert_eq!(h.model.calls(), 0);
}

#[tokio::test]
async fn a_real_monotonic_breach_wakes_the_observer() {
    let h = harness(ObserverConfig::default(), vec![Ok(nudge())]);
    h.engine.observe_start(strip("tc_1", 0, 10));

    h.clock.set(9_999);
    assert!(
        h.engine.tick("ses_root", tree(), None).await.is_none(),
        "one millisecond before the deadline must stay quiet"
    );
    assert_eq!(h.model.calls(), 0);

    h.clock.set(10_000);
    let run = h.engine.tick("ses_root", tree(), None).await;
    assert!(
        matches!(run, Some(ObserverRun::Verdict { .. })),
        "a genuine intervene_s breach is overdue, got {run:?}"
    );
    assert_eq!(h.model.calls(), 1);
}

#[tokio::test]
async fn a_backward_wall_jump_does_not_suppress_a_genuinely_overdue_strip() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_calls_per_min: 100,
        ..ObserverConfig::default()
    };
    let none = r#"{"action":"none","reason":"still working"}"#.to_owned();
    let h = harness(cfg, vec![Ok(none.clone()), Ok(none)]);
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.clock.set(60_000);
    // NTP corrects the wall clock back one hour; the strip is still overdue in
    // real (monotonic) terms.
    h.clock.set_wall(60_000 - 3_600_000);

    assert!(
        matches!(
            h.engine.tick("ses_root", tree(), None).await,
            Some(ObserverRun::Verdict { .. })
        ),
        "the first evaluation must fire"
    );
    assert_eq!(h.model.calls(), 1);

    // The 60 s overdue backoff elapses on the monotonic clock. A wall-clock
    // snooze deadline would now be an hour in the future and silently suppress
    // the re-check; a monotonic one expires on schedule.
    h.clock.set_mono(120_000);
    assert!(
        matches!(
            h.engine.tick("ses_root", tree(), None).await,
            Some(ObserverRun::Verdict { .. })
        ),
        "a backward wall jump must not extend the overdue backoff"
    );
    assert_eq!(h.model.calls(), 2);
}

#[tokio::test]
async fn a_snoozed_entry_survives_a_backward_wall_jump() {
    let cfg = ObserverConfig {
        min_interval_ms: 0,
        max_calls_per_min: 100,
        ..ObserverConfig::default()
    };
    let none = r#"{"action":"none","reason":"still working"}"#.to_owned();
    let h = harness(cfg, vec![Ok(none.clone()), Ok(none)]);
    h.engine.observe_start(strip("tc_1", 0, 60));
    h.clock.set(60_000);
    h.engine.tick("ses_root", tree(), None).await;
    assert_eq!(h.model.calls(), 1);
    // The strip is snoozed until mono 120_000.

    // A backward wall jump must neither drop the snooze nor let it fire: the
    // entry is keyed on the monotonic clock, so nothing changes for it.
    h.clock.set_wall(60_000 - 3_600_000);
    assert!(
        !matches!(
            h.engine.tick("ses_root", tree(), None).await,
            Some(ObserverRun::Verdict { .. })
        ),
        "the snooze must still hold inside its monotonic window"
    );
    assert_eq!(h.model.calls(), 1, "snooze survives a backward wall jump");

    // A forward wall jump must not expire it early either.
    h.clock.set_wall(60_000 + 3_600_000);
    assert!(
        !matches!(
            h.engine.tick("ses_root", tree(), None).await,
            Some(ObserverRun::Verdict { .. })
        ),
        "a forward wall jump must not expire the snooze early"
    );
    assert_eq!(h.model.calls(), 1);

    // Only real elapsed time ends the snooze.
    h.clock.set_mono(120_000);
    assert!(
        matches!(
            h.engine.tick("ses_root", tree(), None).await,
            Some(ObserverRun::Verdict { .. })
        ),
        "the snooze expires when its monotonic window ends"
    );
    assert_eq!(h.model.calls(), 2);
}
