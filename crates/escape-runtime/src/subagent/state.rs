use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;

use escape_subagents::{Limits, SiblingBudget, SpawnBudget, WriteBudget};

use super::digest::DIGEST_CACHE_CAPACITY;
use super::settings::SubagentSettings;

/// Maximum lifetime of an armed streaming subagent caller pre-warm entry.
pub(super) const PREWARM_TTL_MS: i64 = 10_000;

/// Pre-loaded caller metadata computed concurrently while `subagent` JSON args stream.
#[derive(Clone, Debug)]
pub(crate) struct WarmCallerData {
    pub(crate) parent: escape_subagents::SessionNode,
    pub(crate) parent_info: escape_types::SessionInfo,
    pub(crate) flags: escape_config::SessionFlags,
    pub(crate) settings: SubagentSettings,
    pub(crate) available_agents: Vec<String>,
    pub(crate) primary_only: Vec<String>,
    pub(crate) quota_usage: Option<Vec<escape_store::ModelUsageRow>>,
}

#[derive(Clone, Debug)]
pub(super) struct WarmCallerSlot {
    pub(super) created_ms: i64,
    pub(super) cell: Arc<tokio::sync::OnceCell<Arc<WarmCallerData>>>,
}

/// Per-runtime mutable tool state: rate budgets, active watcher set, and the digest cache.
#[derive(Debug, Default)]
pub(crate) struct SubagentState {
    pub(super) spawn: std::collections::HashMap<String, SpawnBudget>,
    pub(super) siblings: std::collections::HashMap<String, SiblingBudget>,
    pub(super) writes: std::collections::HashMap<String, WriteBudget>,
    pub(super) digests: DigestCache,
    pub(super) digest_rate: std::collections::HashMap<String, VecDeque<i64>>,
    pub(crate) active_watchers: HashMap<(String, String), (u64, String)>,
    pub(crate) talk_watcher_ids: HashSet<u64>,
    pub(crate) restarting: HashSet<String>,
    pub(super) next_watcher_id: u64,
    pub(super) seen_queue_inbox_ids: std::collections::HashMap<String, HashSet<String>>,
    pub(super) in_flight_spawns: HashMap<String, u32>,
    pub(super) warm_callers: std::collections::HashMap<String, WarmCallerSlot>,
}

impl SubagentState {
    pub(super) fn alloc_watcher_id(&mut self) -> u64 {
        self.next_watcher_id = self.next_watcher_id.saturating_add(1);
        self.next_watcher_id
    }

    pub(super) fn spawn_budget(
        &mut self,
        session: &str,
        limits: &Limits,
        current_children: u32,
    ) -> &mut SpawnBudget {
        let rate = limits.max_children.clamp(16, 64);
        let in_flight = self.in_flight_spawns.get(session).copied().unwrap_or(0);
        let effective = current_children.saturating_add(in_flight);
        let budget = self
            .spawn
            .entry(session.to_owned())
            .or_insert_with(|| SpawnBudget::new(limits.max_children, rate));
        budget.reconfigure(limits.max_children, rate);
        budget.sync_active(effective);
        budget
    }

    pub(super) fn reserve_in_flight(&mut self, session: &str, count: u32) {
        let entry = self.in_flight_spawns.entry(session.to_owned()).or_insert(0);
        *entry = entry.saturating_add(count);
    }

    pub(super) fn release_in_flight(&mut self, session: &str, count: u32) {
        if let Some(entry) = self.in_flight_spawns.get_mut(session) {
            *entry = entry.saturating_sub(count);
            if *entry == 0 {
                self.in_flight_spawns.remove(session);
            }
        }
    }

    pub(crate) fn sibling_budget(&mut self, session: &str, limits: &Limits) -> &mut SiblingBudget {
        self.siblings
            .entry(session.to_owned())
            .or_insert_with(|| SiblingBudget::from_limits(limits))
    }

    pub(super) fn write_budget(&mut self, session: &str, limits: &Limits) -> &mut WriteBudget {
        self.writes
            .entry(session.to_owned())
            .or_insert_with(|| WriteBudget::from_limits(limits))
    }

    pub(super) fn has_unseen_queue_ids(&self, session: &str, ids: &[String]) -> bool {
        let Some(seen) = self.seen_queue_inbox_ids.get(session) else {
            return !ids.is_empty();
        };
        ids.iter().any(|id| !seen.contains(id))
    }

    pub(super) fn mark_queue_ids_seen(&mut self, session: &str, ids: &[String]) {
        if ids.is_empty() {
            return;
        }
        let seen = self
            .seen_queue_inbox_ids
            .entry(session.to_owned())
            .or_default();
        for id in ids {
            seen.insert(id.clone());
        }
    }

    pub(crate) fn clear_queue_ids_seen(&mut self, session: &str) {
        self.seen_queue_inbox_ids.remove(session);
    }
}

#[derive(Debug, Default)]
pub(super) struct DigestCache {
    pub(super) entries: VecDeque<(String, String)>,
}

impl DigestCache {
    pub(super) fn get(&mut self, key: &str) -> Option<String> {
        let index = self.entries.iter().position(|(stored, _)| stored == key)?;
        let entry = self.entries.remove(index)?;
        let value = entry.1.clone();
        self.entries.push_back(entry);
        Some(value)
    }

    pub(super) fn put(&mut self, key: String, value: String) {
        if let Some(index) = self.entries.iter().position(|(stored, _)| stored == &key) {
            self.entries.remove(index);
        }
        while self.entries.len() >= DIGEST_CACHE_CAPACITY {
            self.entries.pop_front();
        }
        self.entries.push_back((key, value));
    }
}
