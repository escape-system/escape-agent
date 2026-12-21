use super::apply_step_limit;
use crate::runtime::waits::WaitManager;
use escape_types::{WaitId, WaitInfo, WaitKind, WaitStatus};
use serde_json::json;

fn wait_info(session: &str, kind: WaitKind, can_background: bool) -> WaitInfo {
    let id = WaitId::new();
    WaitInfo {
        id,
        session_id: session.to_owned(),
        tool_call_id: "call_wait".to_owned(),
        kind,
        target_id: "target_1".to_owned(),
        can_background,
        status: WaitStatus::Foreground,
        created: 1_760_000_000_000,
        detached: None,
        settled: None,
        reason: None,
    }
}

#[test]
fn wait_manager_first_wins_and_terminal_is_absorbing() {
    let mut manager = WaitManager::default();
    let info = wait_info("ses_root", WaitKind::Shell, true);
    let wait_id = info.id.clone();
    let rx = manager.register("ses_root", "/work", info);
    assert!(!*rx.borrow());
    assert_eq!(manager.snapshot("ses_root").len(), 1);

    let (directory, detached) = manager
        .detach_session("ses_root", 100)
        .expect("foreground wait detaches");
    assert_eq!(directory, "/work");
    assert_eq!(detached.len(), 1);
    assert_eq!(detached[0].status, WaitStatus::Detached);
    assert_eq!(detached[0].detached, Some(100));
    assert!(manager.detach_session("ses_root", 101).is_none());
    assert!(
        manager
            .settle(
                "ses_root",
                &wait_id,
                WaitStatus::Timeout,
                Some("timeout"),
                102,
                true,
            )
            .is_none()
    );
    let (_, settled, previous) = manager
        .settle(
            "ses_root",
            &wait_id,
            WaitStatus::Completed,
            None,
            103,
            false,
        )
        .expect("detached wait settles on its real terminal state");
    assert_eq!(previous, WaitStatus::Detached);
    assert_eq!(settled.status, WaitStatus::Completed);
    assert_eq!(settled.settled, Some(103));
    assert!(manager.snapshot("ses_root").is_empty());
    assert!(
        manager
            .settle("ses_root", &wait_id, WaitStatus::Failed, None, 104, false,)
            .is_none()
    );
}

#[test]
fn wait_manager_completion_that_commits_before_detach_wins() {
    let mut manager = WaitManager::default();
    let info = wait_info("ses_root", WaitKind::Subagent, true);
    let wait_id = info.id.clone();
    let rx = manager.register("ses_root", "/work", info);
    let (_, settled, previous) = manager
        .settle("ses_root", &wait_id, WaitStatus::Completed, None, 10, false)
        .expect("foreground wait completes");
    assert_eq!(previous, WaitStatus::Foreground);
    assert_eq!(settled.status, WaitStatus::Completed);
    assert!(manager.detach_session("ses_root", 11).is_none());
    assert!(
        manager
            .settle("ses_root", &wait_id, WaitStatus::Failed, None, 12, false,)
            .is_none()
    );
    assert!(!*rx.borrow());
}

#[test]
fn wait_manager_detaches_parallel_waits_in_creation_order_per_session() {
    let mut manager = WaitManager::default();
    let first = wait_info("ses_root", WaitKind::Shell, true);
    let second = wait_info("ses_root", WaitKind::Subagent, true);
    let locked = wait_info("ses_root", WaitKind::Other, false);
    let child = wait_info("ses_child", WaitKind::Shell, true);
    let first_id = first.id.clone();
    let second_id = second.id.clone();
    let locked_id = locked.id.clone();
    let child_id = child.id.clone();
    let first_rx = manager.register("ses_root", "/work", first);
    let second_rx = manager.register("ses_root", "/work", second);
    let locked_rx = manager.register("ses_root", "/work", locked);
    let child_rx = manager.register("ses_child", "/work", child);

    let (_, detached) = manager
        .detach_session("ses_root", 20)
        .expect("parallel foreground waits detach together");
    let ids: Vec<&WaitId> = detached.iter().map(|wait| &wait.id).collect();
    assert_eq!(ids, vec![&first_id, &second_id]);
    assert!(*first_rx.borrow() && *second_rx.borrow());
    assert!(!*locked_rx.borrow());
    assert!(!*child_rx.borrow());
    let root_snapshot = manager.snapshot("ses_root");
    assert_eq!(root_snapshot.len(), 3);
    assert_eq!(root_snapshot[0].id, first_id);
    assert_eq!(root_snapshot[1].id, second_id);
    assert_eq!(root_snapshot[2].id, locked_id);
    assert_eq!(root_snapshot[0].status, WaitStatus::Detached);
    assert_eq!(root_snapshot[1].status, WaitStatus::Detached);
    assert_eq!(root_snapshot[2].status, WaitStatus::Foreground);
    assert_eq!(manager.snapshot("ses_child")[0].id, child_id);
    assert!(manager.detach_session("ses_root", 21).is_none());
    let (_, detached_child) = manager
        .detach_session("ses_child", 22)
        .expect("child session detaches its own wait");
    assert_eq!(detached_child.len(), 1);
    assert_eq!(detached_child[0].id, child_id);
    assert!(*child_rx.borrow());
}

#[test]
fn step_limit_qualifies_a_completed_envelope() {
    let mut metadata = json!({"state": "completed"});
    let body = apply_step_limit(
        "<subagent state=\"completed\">x</subagent>",
        &mut metadata,
        Some(7),
    );
    assert_eq!(
        metadata,
        json!({"state": "completed", "stepLimit": true, "steps": 7})
    );
    assert!(body.ends_with("\n[step budget exhausted after 7 steps; result may be incomplete]"));
}

#[test]
fn no_step_limit_leaves_the_envelope_untouched() {
    let mut metadata = json!({"state": "completed"});
    assert_eq!(apply_step_limit("x", &mut metadata, None), "x");
    assert_eq!(metadata, json!({"state": "completed"}));
}

#[test]
fn coordinator_timeout_floor_preserves_short_test_budgets() {
    use super::effective_child_timeout;
    use escape_subagents::Role;
    use std::time::Duration;

    assert_eq!(
        effective_child_timeout(Duration::from_secs(3600), Role::Coordinator),
        Duration::from_secs(7200)
    );
    assert_eq!(
        effective_child_timeout(Duration::from_secs(10800), Role::Coordinator),
        Duration::from_secs(10800)
    );
    assert_eq!(
        effective_child_timeout(Duration::from_secs(1), Role::Coordinator),
        Duration::from_secs(1)
    );
    assert_eq!(
        effective_child_timeout(Duration::from_secs(3600), Role::Subagent),
        Duration::from_secs(3600)
    );
}

#[test]
fn timeout_detail_parsing_and_progress_aware_wall_cap() {
    use super::child::parse_timeout_detail;
    use super::watcher::timeout_failure;
    use std::time::Duration;

    assert_eq!(
        parse_timeout_detail("inactivity:1805:1800"),
        ("inactivity", Some(1805), Some(1800))
    );
    assert_eq!(
        parse_timeout_detail("wall_cap:14400:12"),
        ("wall_cap", Some(14400), Some(12))
    );
    let (state, msg, reason) =
        timeout_failure("ses_abc", Duration::from_secs(1800), "inactivity:1805:1800");
    assert_eq!(state, "failed");
    assert!(msg.contains("timed out after 1800s"));
    assert!(msg.contains("subagent(sessionID=\"ses_abc\""));
    assert!(msg.contains("inactivity; elapsed 1805s, last progress 1800s ago"));
    assert_eq!(reason.as_deref(), Some("timeout after 1800s"));
}
