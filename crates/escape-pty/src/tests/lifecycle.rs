use std::time::Duration;

use tokio::time::{Instant, timeout};

use super::{
    POLL, WAIT, create_or_skip, exit_request, request, shell_guard, wait_exit,
    wait_output_contains, wait_snapshot_contains,
};
use crate::{PtyConfig, PtyError, PtyEvent, PtyManager};

#[tokio::test]
async fn create_write_read_echo() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let mut events = manager.subscribe();
    let Some(info) = create_or_skip(&manager, request("echo")) else {
        return;
    };
    assert!(info.running);
    assert!(info.pid.is_some());
    assert_eq!((info.cols, info.rows), (80, 24));
    assert!(info.created_ms > 0);

    manager.write("echo", b"echo hello\r").expect("write");
    let output = wait_output_contains(&mut events, "echo", "hello").await;
    assert!(output.contains("hello"), "output: {output:?}");

    let snapshot = wait_snapshot_contains(&manager, "echo", "hello").await;
    assert!(snapshot.contains("hello"));
    assert!(!snapshot.contains('\r'));

    let info = manager.info("echo").expect("info");
    assert!(info.output_bytes > 0);
    assert!(!info.running || info.pid.is_some());
    assert!(manager.list().iter().any(|item| item.id == "echo"));

    manager.shutdown();
}

#[tokio::test]
async fn duplicate_and_unknown_ids() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let Some(_) = create_or_skip(&manager, request("dup")) else {
        return;
    };
    assert!(matches!(
        manager.create(request("dup")),
        Err(PtyError::Conflict { .. })
    ));
    assert!(matches!(
        manager.remove("dup"),
        Err(PtyError::Running { .. })
    ));
    assert!(matches!(
        manager.write("missing", b"x"),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.snapshot("missing", 1),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.read_rows("missing", 0, 1),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.resize("missing", 1, 1),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.replay("missing", None),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.terminate("missing"),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.remove("missing"),
        Err(PtyError::NotFound { .. })
    ));
    assert!(manager.info("missing").is_none());
    manager.shutdown();
}

#[tokio::test]
async fn max_live_limit_and_reuse() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig {
        max_live: 1,
        ..PtyConfig::default()
    });
    let Some(_) = create_or_skip(&manager, request("one")) else {
        return;
    };
    assert!(matches!(
        manager.create(request("two")),
        Err(PtyError::Limit { limit: 1 })
    ));

    let mut events = manager.subscribe();
    manager.terminate("one").expect("terminate");
    let exit = wait_exit(&mut events, "one").await;
    assert!(exit.is_some());
    assert!(!manager.info("one").expect("info").running);

    let Some(_) = create_or_skip(&manager, request("two")) else {
        return;
    };
    assert!(manager.info("two").is_some());
    manager.shutdown();
}

#[tokio::test]
async fn retained_exited_terminals_are_evicted_oldest_first() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig {
        max_live: 4,
        retained_exited: 2,
        ..PtyConfig::default()
    });
    let mut events = manager.subscribe();
    for id in ["e1", "e2", "e3"] {
        if create_or_skip(&manager, exit_request(id)).is_none() {
            return;
        }
        let exit = wait_exit(&mut events, id).await;
        assert_eq!(exit, Some(0), "unexpected exit for {id}");
    }

    let deadline = Instant::now() + WAIT;
    loop {
        let infos = manager.list();
        let ids: Vec<&str> = infos.iter().map(|info| info.id.as_str()).collect();
        if ids.len() == 2 && !ids.contains(&"e1") {
            assert!(ids.contains(&"e3"));
            break;
        }
        assert!(
            Instant::now() < deadline,
            "exited retention did not settle: {ids:?}"
        );
        tokio::time::sleep(POLL).await;
    }
    manager.shutdown();
}

#[tokio::test]
async fn terminate_emits_one_exit_and_remove_deletes() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let mut events = manager.subscribe();
    let Some(_) = create_or_skip(&manager, request("term")) else {
        return;
    };
    manager.terminate("term").expect("terminate");
    let exit = wait_exit(&mut events, "term").await;
    assert!(exit.is_some());
    let info = manager.info("term").expect("exited info retained");
    assert!(!info.running);
    assert_eq!(info.exit, exit);

    manager
        .terminate("term")
        .expect("second terminate is a no-op");

    let deadline = Instant::now() + Duration::from_millis(250);
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break;
        }
        match timeout(remaining, events.recv()).await {
            Ok(Ok(PtyEvent::Exited { .. })) => panic!("duplicate exit event"),
            Ok(Ok(_)) => {}
            Ok(Err(_)) | Err(_) => break,
        }
    }

    manager.remove("term").expect("remove exited");
    assert!(manager.info("term").is_none());
    manager.shutdown();
}

#[tokio::test]
async fn shutdown_terminates_everything_and_rejects_creates() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let Some(_) = create_or_skip(&manager, request("s1")) else {
        return;
    };
    if create_or_skip(&manager, request("s2")).is_none() {
        return;
    }
    let mut events = manager.subscribe();
    manager.shutdown();
    manager.shutdown();

    assert!(manager.list().is_empty());
    assert!(manager.info("s1").is_none());
    assert!(matches!(
        manager.terminate("s1"),
        Err(PtyError::NotFound { .. })
    ));
    assert!(matches!(
        manager.create(request("after")),
        Err(PtyError::Shutdown)
    ));

    let mut exited = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let PtyEvent::Exited { id, .. } = event {
            exited.push(id);
        }
    }
    exited.sort();
    assert_eq!(exited, vec!["s1".to_string(), "s2".to_string()]);
}

#[tokio::test]
async fn cloned_manager_shares_state() {
    let _guard = shell_guard().await;
    let manager = PtyManager::new(PtyConfig::default());
    let clone = manager.clone();
    let Some(_) = create_or_skip(&manager, request("shared")) else {
        return;
    };
    assert!(clone.info("shared").is_some());
    assert_eq!(clone.config().max_live, manager.config().max_live);
    clone.shutdown();
    assert!(manager.list().is_empty());
}

#[test]
fn manager_is_clone_send_sync() {
    fn assert_traits<T: Clone + Send + Sync>() {}
    assert_traits::<PtyManager>();
}

#[test]
fn defaults_match_documented_limits() {
    let config = PtyConfig::default();
    assert_eq!(config.max_live, 32);
    assert_eq!(config.retained_exited, 16);
    assert_eq!(config.buffer_bytes, 1024 * 1024);
    assert_eq!(config.read_rows_default, 100);
}
