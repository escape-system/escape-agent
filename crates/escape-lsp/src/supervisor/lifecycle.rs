//! Slot state machine, spawn deduplication, eviction, and idle sweeper.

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
        shared.await.map_err(|error| error.duplicate())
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
                    let attempt = slot
                        .failures
                        .fetch_add(1, Ordering::AcqRel)
                        .saturating_add(1);
                    if attempt >= 2 {
                        let index = usize::try_from(attempt.saturating_sub(2))
                            .unwrap_or(usize::MAX)
                            .min(2);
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
        if self.inner.shutting_down.load(Ordering::Acquire) || !self.inner.is_slot_registered(slot)
        {
            return async { Err(Arc::new(LspError::Disabled)) }.boxed().shared();
        }
        match &*state {
            SlotState::Spawning(existing) => existing.clone(),
            SlotState::Ready { client, .. } if !client.is_exited() => {
                let existing = Arc::clone(client);
                async move { Ok(existing) }.boxed().shared()
            }
            SlotState::Broken {
                until,
                failures,
                permanent,
                reason,
            } if *permanent || Instant::now() < *until => {
                let error = Arc::new(LspError::Backoff {
                    server: slot.key.server_id.clone(),
                    failures: *failures,
                    reason: reason.clone(),
                });
                async move { Err(error) }.boxed().shared()
            }
            _ => {
                let generation = *self.inner.generation.borrow();
                let started = self.start_spawn(Arc::clone(slot), server, argv, generation);
                *state = SlotState::Spawning(started.clone());
                started
            }
        }
    }

    fn start_spawn(
        &self,
        slot: Arc<Slot>,
        server: &LspServerConfig,
        argv: Vec<String>,
        generation: u64,
    ) -> SpawnFuture {
        let inner = Arc::clone(&self.inner);
        let server = server.clone();
        async move { inner.spawn_client(slot, &server, argv, generation).await }
            .boxed()
            .shared()
    }

    async fn make_room(&self, cost: usize, generation: u64) -> Result<BudgetLease, LspError> {
        loop {
            if *self.inner.generation.borrow() != generation
                || self.inner.shutting_down.load(Ordering::Acquire)
            {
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
                    return Ok(BudgetLease {
                        inner: Arc::clone(&self.inner),
                        cost,
                        active: true,
                    });
                }
            }
            let Some(victim) = self.pick_victim().await else {
                return Err(LspError::BudgetExceeded {
                    max: max_servers,
                    slots: self.inner.options.slot_budget,
                });
            };
            let _ = self.evict_slot(&victim).await;
        }
    }

    async fn pick_victim(&self) -> Option<Arc<Slot>> {
        let slots: Vec<Arc<Slot>> = self.inner.slots.lock().values().cloned().collect();
        let mut best: Option<(bool, Instant, Arc<Slot>)> = None;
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
                Some((best_heavy, best_used, _)) => {
                    (heavy && !*best_heavy) || (heavy == *best_heavy && used < *best_used)
                }
            };
            if better {
                best = Some((heavy, used, Arc::clone(&slot)));
            }
        }
        best.map(|(_, _, slot)| slot)
    }

    async fn evict_slot(&self, slot: &Arc<Slot>) -> bool {
        let Some(client) = take_ready_slot(&self.inner, slot, |client| {
            client.is_exited() || client.in_flight() == 0
        })
        .await
        else {
            return false;
        };
        client.shutdown().await;
        self.inner.release(slot.cost);
        let _ = self.inner.events.send(LspEvent::Updated);
        true
    }
}

enum Action {
    Return(Result<Arc<LspClient>, LspError>),
    Await(SpawnFuture),
    Start,
}

struct BudgetLease {
    inner: Arc<Inner>,
    cost: usize,
    active: bool,
}

impl BudgetLease {
    fn defuse(&mut self) {
        self.active = false;
    }
}

impl Drop for BudgetLease {
    fn drop(&mut self) {
        if self.active {
            self.inner.release(self.cost);
        }
    }
}

impl Inner {
    pub(super) fn release(&self, cost: usize) {
        let mut budget = self.budget.lock();
        budget.clients = budget.clients.saturating_sub(1);
        budget.slots = budget.slots.saturating_sub(cost);
    }

    fn is_slot_registered(&self, slot: &Arc<Slot>) -> bool {
        self.slots
            .lock()
            .get(&slot.key)
            .is_some_and(|current| Arc::ptr_eq(current, slot))
    }

    fn is_spawn_stale(&self, slot: &Arc<Slot>, generation: u64) -> bool {
        *self.generation.borrow() != generation
            || self.shutting_down.load(Ordering::Acquire)
            || !self.is_slot_registered(slot)
    }

    async fn spawn_client(
        self: &Arc<Self>,
        slot: Arc<Slot>,
        server: &LspServerConfig,
        argv: Vec<String>,
        generation: u64,
    ) -> Result<Arc<LspClient>, Arc<LspError>> {
        let mut gen_rx = self.generation.subscribe();
        if self.is_spawn_stale(&slot, generation) {
            return Err(Arc::new(LspError::Disabled));
        }
        let supervisor = LspSupervisor {
            inner: Arc::clone(self),
        };
        let mut lease = match supervisor.make_room(slot.cost, generation).await {
            Ok(lease) => lease,
            Err(error) => {
                let mut state = slot.state.lock().await;
                if matches!(&*state, SlotState::Spawning(_)) {
                    *state = SlotState::Cold;
                }
                return Err(Arc::new(error));
            }
        };
        let request = SpawnRequest {
            server: server.clone(),
            root: slot.key.root.clone(),
            argv,
            events: self.events.clone(),
            init_timeout: self.options.init_timeout,
            request_timeout: self.options.request_timeout,
            diagnostics_wait: self.options.diagnostics_wait,
        };
        let spawned = tokio::select! {
            result = LspClient::spawn(request) => Some(result),
            () = async {
                let _ = gen_rx.wait_for(|&current| current != generation).await;
            } => None,
        };
        let Some(spawned) = spawned else {
            let mut state = slot.state.lock().await;
            if matches!(&*state, SlotState::Spawning(_)) {
                *state = SlotState::Cold;
            }
            return Err(Arc::new(LspError::Disabled));
        };
        match spawned {
            Ok(client) => {
                let client = Arc::new(client);
                let mut state = slot.state.lock().await;
                if self.is_spawn_stale(&slot, generation) {
                    if matches!(&*state, SlotState::Spawning(_)) {
                        *state = SlotState::Cold;
                    }
                    drop(state);
                    client.shutdown().await;
                    // `lease` drops here and releases `slot.cost` once.
                    return Err(Arc::new(LspError::Disabled));
                }
                lease.defuse();
                *state = SlotState::Ready {
                    client: Arc::clone(&client),
                    ready_at: Instant::now(),
                };
                drop(state);
                let _ = self.events.send(LspEvent::Updated);
                Ok(client)
            }
            Err(error) => {
                let mut state = slot.state.lock().await;
                if self.is_spawn_stale(&slot, generation) {
                    if matches!(&*state, SlotState::Spawning(_)) {
                        *state = SlotState::Cold;
                    }
                    return Err(Arc::new(LspError::Disabled));
                }
                let attempt = slot
                    .failures
                    .fetch_add(1, Ordering::AcqRel)
                    .saturating_add(1);
                let index = usize::try_from(attempt.saturating_sub(1))
                    .unwrap_or(usize::MAX)
                    .min(2);
                let delay = self.options.backoff[index];
                let permanent = error.is_permanent();
                *state = SlotState::Broken {
                    until: Instant::now() + delay,
                    failures: attempt,
                    permanent,
                    reason: error.to_string(),
                };
                drop(state);
                let _ = self.events.send(LspEvent::Updated);
                Err(Arc::new(error))
            }
        }
    }
}

async fn take_ready_slot(
    inner: &Inner,
    slot: &Arc<Slot>,
    predicate: impl FnOnce(&LspClient) -> bool,
) -> Option<Arc<LspClient>> {
    let mut state = slot.state.lock().await;
    let SlotState::Ready { client, .. } = &*state else {
        return None;
    };
    if !predicate(client) {
        return None;
    }
    {
        let mut slots = inner.slots.lock();
        if !slots
            .get(&slot.key)
            .is_some_and(|current| Arc::ptr_eq(current, slot))
        {
            return None;
        }
        slots.remove(&slot.key);
    }
    let client = Arc::clone(client);
    *state = SlotState::Cold;
    Some(client)
}

async fn sweep(inner: &Arc<Inner>) {
    let ttl = inner.options.idle_ttl;
    let slots: Vec<Arc<Slot>> = inner.slots.lock().values().cloned().collect();
    for slot in slots {
        let Some(client) = take_ready_slot(inner, &slot, |client| {
            client.in_flight() == 0 && client.last_used().elapsed() >= ttl
        })
        .await
        else {
            continue;
        };
        client.shutdown().await;
        inner.release(slot.cost);
        let _ = inner.events.send(LspEvent::Updated);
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

#[cfg(test)]
#[path = "tests.rs"]
mod tests;
