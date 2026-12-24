use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use futures_util::future::{FutureExt, join_all};
use serde_json::json;
use tokio::sync::broadcast::error::TryRecvError;

use crate::LspEvent;
use crate::config::{LspConfig, LspServerConfig};
use crate::error::LspError;
use crate::supervisor::{LspSupervisor, ServerKey, Slot, SlotState, SupervisorOptions};

use super::BudgetLease;

fn test_options() -> SupervisorOptions {
    SupervisorOptions {
        max_servers: 2,
        slot_budget: 4,
        init_timeout: Duration::from_secs(1),
        idle_ttl: Duration::from_secs(60),
        sweep_interval: Duration::from_secs(60),
        backoff: [
            Duration::from_millis(120),
            Duration::from_millis(240),
            Duration::from_millis(480),
        ],
        request_timeout: Duration::from_secs(1),
        diagnostics_wait: Duration::from_secs(1),
        start_sweeper: false,
    }
}

fn test_server(id: &str) -> LspServerConfig {
    LspServerConfig {
        id: id.to_owned(),
        name: id.to_owned(),
        command: vec!["missing-lsp".to_owned()],
        extensions: vec![".fake".to_owned()],
        disabled: false,
        env: BTreeMap::new(),
        initialization: None,
    }
}

#[tokio::test]
async fn concurrent_failed_spawns_increment_failures_once_and_emit_once() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = LspConfig::from_config(&json!({"lsp": true, "lsp_install": false}));
    let supervisor = LspSupervisor::with_options(config, &root, test_options());
    let mut events = supervisor.subscribe();

    let server = test_server("missing");
    let key = ServerKey {
        server_id: server.id.clone(),
        root: root.clone(),
    };
    let missing_bin = root
        .join("no-such-lsp-binary")
        .to_string_lossy()
        .into_owned();

    let results = join_all(
        (0..6).map(|_| supervisor.ensure(&key, server.clone(), vec![missing_bin.clone()])),
    )
    .await;
    for result in results {
        assert!(
            matches!(
                result,
                Err(LspError::Spawn { .. } | LspError::Backoff { failures: 1, .. })
            ),
            "{result:?}"
        );
    }

    let slot = Arc::clone(
        supervisor
            .inner
            .slots
            .lock()
            .get(&key)
            .expect("slot exists"),
    );
    assert_eq!(slot.failures.load(Ordering::Acquire), 1);

    let budget = supervisor.inner.budget.lock();
    assert_eq!(budget.clients, 0);
    assert_eq!(budget.slots, 0);
    drop(budget);

    let mut updated = 0;
    while let Ok(event) = events.try_recv() {
        if matches!(event, LspEvent::Updated) {
            updated += 1;
        }
    }
    assert_eq!(updated, 1);
    assert!(matches!(events.try_recv(), Err(TryRecvError::Empty)));
}

#[tokio::test]
async fn evict_slot_does_not_double_release_after_action_for_released() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = LspConfig::from_config(&json!({"lsp": true, "lsp_install": false}));
    let supervisor = LspSupervisor::with_options(config, &root, test_options());

    let key_a = ServerKey {
        server_id: "a".to_owned(),
        root: root.clone(),
    };
    let slot_a = Arc::new(Slot::new(key_a.clone(), "a".to_owned(), 1));
    *slot_a.state.lock().await = SlotState::Ready {
        client: Arc::new(crate::client::tests::test_exited("a", root)),
        ready_at: Instant::now(),
    };
    supervisor
        .inner
        .slots
        .lock()
        .insert(key_a, Arc::clone(&slot_a));
    {
        let mut budget = supervisor.inner.budget.lock();
        budget.clients = 2;
        budget.slots = 2;
    }

    let _ = supervisor.action_for(&slot_a).await;
    {
        let budget = supervisor.inner.budget.lock();
        assert_eq!(budget.clients, 1);
        assert_eq!(budget.slots, 1);
    }

    assert!(!supervisor.evict_slot(&slot_a).await);
    let budget = supervisor.inner.budget.lock();
    assert_eq!(budget.clients, 1);
    assert_eq!(budget.slots, 1);
}

#[tokio::test]
async fn shutdown_all_awaits_spawning_slot_and_preserves_other_budget() {
    let dir = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(dir.path()).unwrap();
    let config = LspConfig::from_config(&json!({"lsp": true, "lsp_install": false}));
    let supervisor = LspSupervisor::with_options(config, &root, test_options());

    let key_a = ServerKey {
        server_id: "a".to_owned(),
        root,
    };
    let slot_a = Arc::new(Slot::new(key_a.clone(), "a".to_owned(), 1));
    let initial_gen = *supervisor.inner.generation.borrow();
    let mut gen_rx = supervisor.inner.generation.subscribe();
    let lease = {
        let mut budget = supervisor.inner.budget.lock();
        budget.clients = 2;
        budget.slots = 2;
        BudgetLease {
            inner: Arc::clone(&supervisor.inner),
            cost: 1,
            active: true,
        }
    };
    let shared = async move {
        let _lease = lease;
        let _ = gen_rx.wait_for(|&current| current != initial_gen).await;
        Err(Arc::new(LspError::Disabled))
    }
    .boxed()
    .shared();
    *slot_a.state.lock().await = SlotState::Spawning(shared);
    supervisor.inner.slots.lock().insert(key_a, slot_a);

    supervisor.shutdown_all().await;
    assert_ne!(*supervisor.inner.generation.borrow(), initial_gen);
    assert!(supervisor.inner.slots.lock().is_empty());

    let budget = supervisor.inner.budget.lock();
    assert_eq!(budget.clients, 1);
    assert_eq!(budget.slots, 1);
}
