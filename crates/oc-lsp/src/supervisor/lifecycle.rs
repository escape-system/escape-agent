//! Slot state machine, spawn deduplication, eviction, and idle sweeper.

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use futures_util::future::FutureExt;

use crate::LspEvent;
use crate::client::{LspClient, SpawnRequest};
use crate::config::LspServerConfig;
use crate::error::LspError;

use super::{Inner, LspSupervisor, ServerKey, Slot, SlotState, SpawnFuture};

impl LspSupervisor {
    pub(super) async fn ensure(
        &self,
        key: &ServerKey,
        server: LspServerConfig,
        argv: Vec<String>,
    ) -> Result<Arc<LspClient>, LspError> {
        let slot = self.slot_for(key, &server);
        let action = self.action_for(&slot).await;
        let shared = match action {
            Action::Return(result) => return result,
            Action::Await(shared) => shared,
            Action::Start => self.begin_spawn(&slot, &server, argv).await,
        };
        self.finish_spawn(&slot, shared).await
    }

    fn slot_for(&self, key: &ServerKey, server: &LspServerConfig) -> Arc<Slot> {
        let mut slots = self.inner.slots.lock();
        Arc::clone(slots.entry(key.clone()).or_insert_with(|| {
            Arc::new(Slot::new(
                key.clone(),
                server.name.clone(),
                server.slot_cost(),
            ))
        }))
    }

    async fn action_for(&self, slot: &Arc<Slot>) -> Action {
        const HEALTHY_UPTIME: Duration = Duration::from_secs(30);
        let mut state = slot.state.lock().await;
        match &*state {
            SlotState::Ready { client, .. } if !client.is_exited() => {
                Action::Return(Ok(Arc::clone(client)))
            }
            SlotState::Ready { ready_at, .. } => {
                let elapsed = ready_at.elapsed();
                self.inner.release(slot.cost);
                if elapsed >= HEALTHY_UPTIME {
                    slot.failures.store(0, Ordering::Release);
                    *state = SlotState::Cold;
                    Action::Start
                } else {
                    let attempt = slot.failures.fetch_add(1, Ordering::AcqRel) + 1;
                    if attempt >= 2 {
                        let index = usize::try_from(attempt - 2).unwrap_or(usize::MAX).min(2);
                        let delay = self.inner.options.backoff[index];
                        let reason = "language server exited unexpectedly".to_owned();
                        *state = SlotState::Broken {
                            until: Instant::now() + delay,
                            failures: attempt,
                            permanent: false,
                            reason: reason.clone(),
                        };
                        let _ = self.inner.events.send(LspEvent::Updated);
                        Action::Return(Err(LspError::Backoff {
                            server: slot.key.server_id.clone(),
                            failures: attempt,
                            reason,
                        }))
                    } else {
                        *state = SlotState::Cold;
                        Action::Start
                    }
                }
            }
            SlotState::Spawning(shared) => Action::Await(shared.clone()),
            SlotState::Broken {
                until,
                failures,
                permanent,
                reason,
            } => {
                if *permanent || Instant::now() < *until {
                    Action::Return(Err(LspError::Backoff {
                        server: slot.key.server_id.clone(),
                        failures: *failures,
                        reason: reason.clone(),
                    }))
                } else {
                    Action::Start
                }
            }
            SlotState::Cold => Action::Start,
        }
    }

    async fn begin_spawn(
        &self,
        slot: &Arc<Slot>,
        server: &LspServerConfig,
        argv: Vec<String>,
    ) -> SpawnFuture {
        let mut state = slot.state.lock().await;
        match &*state {
            SlotState::Spawning(existing) => existing.clone(),
            SlotState::Ready { client, .. } if !client.is_exited() => {
                let existing = Arc::clone(client);
                async move { Ok(existing) }.boxed().shared()
            }
            _ => {
                let started = self.start_spawn(server, slot.key.root.clone(), argv);
                *state = SlotState::Spawning(started.clone());
                started
            }
        }
    }

    async fn finish_spawn(
        &self,
        slot: &Arc<Slot>,
        shared: SpawnFuture,
    ) -> Result<Arc<LspClient>, LspError> {
        match shared.await {
            Ok(client) => {
                let still_registered = {
                    let slots = self.inner.slots.lock();
                    slots
                        .get(&slot.key)
                        .is_some_and(|current| Arc::ptr_eq(current, slot))
                };
                if !still_registered || self.inner.shutting_down.load(Ordering::Acquire) {
                    client.shutdown().await;
                    return Err(LspError::Disabled);
                }
                *slot.state.lock().await = SlotState::Ready {
                    client: Arc::clone(&client),
                    ready_at: Instant::now(),
                };
                let _ = self.inner.events.send(LspEvent::Updated);
                Ok(client)
            }
            Err(error) => {
                let attempt = slot.failures.fetch_add(1, Ordering::AcqRel) + 1;
                let index = usize::try_from(attempt - 1).unwrap_or(usize::MAX).min(2);
                let delay = self.inner.options.backoff[index];
                let permanent = error.is_permanent();
                *slot.state.lock().await = SlotState::Broken {
                    until: Instant::now() + delay,
                    failures: attempt,
                    permanent,
                    reason: error.to_string(),
                };
                let _ = self.inner.events.send(LspEvent::Updated);
                Err(error.duplicate())
            }
        }
    }

    fn start_spawn(
        &self,
        server: &LspServerConfig,
        root: PathBuf,
        argv: Vec<String>,
    ) -> SpawnFuture {
        let inner = Arc::clone(&self.inner);
        let server = server.clone();
        let cost = server.slot_cost();
        async move { inner.spawn_client(&server, root, argv, cost).await }
            .boxed()
            .shared()
    }

    async fn make_room(&self, cost: usize) -> Result<(), LspError> {
        loop {
            if self.inner.shutting_down.load(Ordering::Acquire) {
                return Err(LspError::Disabled);
            }
            let max_servers = self.inner.max_servers.load(Ordering::Acquire);
            {
                let mut budget = self.inner.budget.lock();
                if budget.clients < max_servers
                    && budget.slots + cost <= self.inner.options.slot_budget
                {
                    budget.clients += 1;
                    budget.slots += cost;
                    return Ok(());
                }
            }
            let Some((key, client, victim_cost)) = self.pick_victim().await else {
                return Err(LspError::BudgetExceeded {
                    max: max_servers,
                    slots: self.inner.options.slot_budget,
                });
            };
            self.evict_slot(key, client, victim_cost).await;
        }
    }

    async fn pick_victim(&self) -> Option<(ServerKey, Arc<LspClient>, usize)> {
        let slots: Vec<Arc<Slot>> = self.inner.slots.lock().values().cloned().collect();
        let mut best: Option<(bool, Instant, ServerKey, Arc<LspClient>, usize)> = None;
        for slot in slots {
            let state = slot.state.lock().await;
            let SlotState::Ready { client, .. } = &*state else {
                continue;
            };
            if client.is_exited() || client.in_flight() > 0 {
                continue;
            }
            let heavy = slot.cost > 1;
            let used = client.last_used();
            let better = match &best {
                None => true,
                Some((best_heavy, best_used, ..)) => {
                    (heavy && !*best_heavy) || (heavy == *best_heavy && used < *best_used)
                }
            };
            if better {
                best = Some((heavy, used, slot.key.clone(), Arc::clone(client), slot.cost));
            }
        }
        best.map(|(_, _, key, client, cost)| (key, client, cost))
    }

    async fn evict_slot(&self, key: ServerKey, client: Arc<LspClient>, cost: usize) {
        if self.inner.slots.lock().remove(&key).is_none() {
            return;
        }
        client.shutdown().await;
        self.inner.release(cost);
        let _ = self.inner.events.send(LspEvent::Updated);
    }
}

enum Action {
    Return(Result<Arc<LspClient>, LspError>),
    Await(SpawnFuture),
    Start,
}

impl Inner {
    fn release(&self, cost: usize) {
        let mut budget = self.budget.lock();
        budget.clients = budget.clients.saturating_sub(1);
        budget.slots = budget.slots.saturating_sub(cost);
    }

    async fn spawn_client(
        self: &Arc<Self>,
        server: &LspServerConfig,
        root: PathBuf,
        argv: Vec<String>,
        cost: usize,
    ) -> Result<Arc<LspClient>, Arc<LspError>> {
        let supervisor = LspSupervisor {
            inner: Arc::clone(self),
        };
        supervisor.make_room(cost).await.map_err(Arc::new)?;
        let request = SpawnRequest {
            server: server.clone(),
            root,
            argv,
            events: self.events.clone(),
            init_timeout: self.options.init_timeout,
            request_timeout: self.options.request_timeout,
            diagnostics_wait: self.options.diagnostics_wait,
        };
        match LspClient::spawn(request).await {
            Ok(client) => {
                if self.shutting_down.load(Ordering::Acquire) {
                    client.shutdown().await;
                    self.release(cost);
                    return Err(Arc::new(LspError::Disabled));
                }
                Ok(Arc::new(client))
            }
            Err(error) => {
                self.release(cost);
                Err(Arc::new(error))
            }
        }
    }
}

async fn sweep(inner: &Arc<Inner>) {
    let ttl = inner.options.idle_ttl;
    let slots: Vec<Arc<Slot>> = inner.slots.lock().values().cloned().collect();
    for slot in slots {
        let expired = {
            let state = slot.state.lock().await;
            match &*state {
                SlotState::Ready { client, .. } => {
                    client.in_flight() == 0 && client.last_used().elapsed() >= ttl
                }
                _ => false,
            }
        };
        if !expired {
            continue;
        }
        if inner.slots.lock().remove(&slot.key).is_none() {
            continue;
        }
        let client = {
            let mut state = slot.state.lock().await;
            match &*state {
                SlotState::Ready { client, .. } => {
                    let c = Arc::clone(client);
                    *state = SlotState::Cold;
                    Some(c)
                }
                _ => None,
            }
        };
        if let Some(client) = client {
            client.shutdown().await;
            inner.release(slot.cost);
            let _ = inner.events.send(LspEvent::Updated);
        }
    }
}

pub(super) fn spawn_sweeper(inner: Weak<Inner>, interval: Duration) {
    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(async move {
            loop {
                tokio::time::sleep(interval).await;
                let Some(inner) = inner.upgrade() else {
                    break;
                };
                sweep(&inner).await;
            }
        });
    }
}
