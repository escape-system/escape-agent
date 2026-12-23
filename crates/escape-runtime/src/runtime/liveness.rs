//! Progress heartbeats and repair-ladder bookkeeping.
//!
//! Heartbeats are memory-only (`≤ 1/s` per source, no database writes): they
//! forward streaming deltas, tool progress, job output and step boundaries to
//! [`escape_observer::ObserverEngine::note_progress`] so a progressing build or
//! long tool is never mistaken for a stall. The same state tracks the
//! runtime-side repair ladder: non-destructive attempts, destructive
//! suppression per target/epoch, and the cached session ancestor links used to
//! propagate child activity to the parent's running strip.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use escape_observer::clock::process_mono_ms;
use escape_store::Store;

use super::{Inner, Runtime};

/// Minimum gap between two engine heartbeats for one source.
const THROTTLE_MS: i64 = 1_000;
const MAX_THROTTLE_ENTRIES: usize = 2_048;
const THROTTLE_RETENTION_MS: i64 = 60_000;
const MAX_ATTEMPTS_PER_KEY: usize = 64;

/// One applied destructive repair, suppressed until progress starts a new
/// target/epoch or the budget window expires.
#[derive(Debug, Clone)]
pub(crate) struct DestructiveRecord {
    pub(crate) keys: Vec<String>,
    pub(crate) kind: &'static str,
    pub(crate) session_id: String,
    pub(crate) call_id: Option<String>,
    pub(crate) at_mono_ms: i64,
}

/// Runtime-local liveness and repair-ladder state.
#[derive(Debug, Default)]
pub(crate) struct LivenessState {
    throttled: HashMap<String, i64>,
    last_progress: HashMap<String, i64>,
    links: HashMap<String, Vec<String>>,
    attempts: HashMap<String, Vec<i64>>,
    destructive: Vec<DestructiveRecord>,
}

impl LivenessState {
    fn allow(&mut self, key: &str, now: i64) -> bool {
        if self
            .throttled
            .get(key)
            .is_some_and(|last| now.saturating_sub(*last) < THROTTLE_MS)
        {
            return false;
        }
        self.throttled.insert(key.to_owned(), now);
        if self.throttled.len() > MAX_THROTTLE_ENTRIES {
            self.throttled
                .retain(|_, at| now.saturating_sub(*at) < THROTTLE_RETENTION_MS);
        }
        true
    }

    /// Progress starts a new ladder epoch for the session and tool call.
    fn note_epoch(&mut self, session: &str, call_id: Option<&str>) {
        self.attempts.remove(session);
        if let Some(call) = call_id {
            self.attempts.remove(call);
        }
        self.destructive.retain(|record| {
            if record.session_id == session {
                return false;
            }
            if let Some(call) = call_id
                && (record.call_id.as_deref() == Some(call)
                    || record.keys.iter().any(|key| key == call))
            {
                return false;
            }
            true
        });
    }

    fn has_links(&self, session: &str) -> bool {
        self.links.contains_key(session)
    }

    fn set_links(&mut self, session: &str, links: Vec<String>) {
        self.links.insert(session.to_owned(), links);
    }

    fn links_for(&self, session: &str) -> Vec<String> {
        self.links.get(session).cloned().unwrap_or_default()
    }

    pub(crate) fn record_attempt(&mut self, keys: &[String], now: i64) {
        for key in keys {
            let entry = self.attempts.entry(key.clone()).or_default();
            entry.push(now);
            if entry.len() > MAX_ATTEMPTS_PER_KEY {
                let excess = entry.len() - MAX_ATTEMPTS_PER_KEY;
                entry.drain(0..excess);
            }
        }
    }

    pub(crate) fn has_attempt(&self, keys: &[String], now: i64, window_ms: i64) -> bool {
        keys.iter().any(|key| {
            self.attempts.get(key).is_some_and(|attempts| {
                attempts
                    .iter()
                    .any(|at| now.saturating_sub(*at) < window_ms)
            })
        })
    }

    pub(crate) fn prune(&mut self, now: i64, window_ms: i64) {
        for attempts in self.attempts.values_mut() {
            attempts.retain(|at| now.saturating_sub(*at) < window_ms);
        }
        self.attempts.retain(|_, attempts| !attempts.is_empty());
        self.destructive
            .retain(|record| now.saturating_sub(record.at_mono_ms) < window_ms);
    }

    pub(crate) fn duplicate_destructive(
        &self,
        keys: &[String],
        kind: &str,
        now: i64,
        window_ms: i64,
    ) -> bool {
        self.destructive.iter().any(|record| {
            record.kind == kind
                && now.saturating_sub(record.at_mono_ms) < window_ms
                && record
                    .keys
                    .iter()
                    .any(|recorded| keys.iter().any(|key| key == recorded))
        })
    }

    pub(crate) fn record_destructive(&mut self, record: DestructiveRecord) {
        self.destructive.push(record);
    }

    pub(crate) fn clear_ladder_for(&mut self, sessions: &[String], call_ids: &[String]) {
        for session in sessions {
            self.attempts.remove(session);
        }
        for call_id in call_ids {
            self.attempts.remove(call_id);
        }
        self.destructive.retain(|record| {
            let matches_session = sessions.iter().any(|s| s == &record.session_id);
            let matches_call = record
                .call_id
                .as_deref()
                .is_some_and(|c| call_ids.iter().any(|id| id == c))
                || record
                    .keys
                    .iter()
                    .any(|k| sessions.iter().any(|s| s == k) || call_ids.iter().any(|c| c == k));
            !(matches_session || matches_call)
        });
    }

    pub(crate) fn clear_ladder(&mut self) {
        self.attempts.clear();
        self.destructive.clear();
    }
}

fn registry() -> &'static Mutex<Vec<Weak<Inner>>> {
    static REGISTRY: OnceLock<Mutex<Vec<Weak<Inner>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(Vec::new()))
}

/// Register a runtime for job-output heartbeats keyed by its store.
pub(crate) fn register_runtime(inner: &Arc<Inner>) {
    let mut registry = registry().lock().expect("liveness registry");
    registry.retain(|entry| entry.strong_count() > 0);
    registry.push(Arc::downgrade(inner));
}

/// Forward a job-output heartbeat to every live runtime sharing `store`.
pub(crate) fn note_progress_for_store(
    store: &Arc<Store>,
    session: &str,
    call_id: Option<&str>,
    source: &str,
) {
    let runtimes: Vec<Runtime> = {
        let mut registry = registry().lock().expect("liveness registry");
        let mut matched = Vec::new();
        registry.retain(|entry| {
            let Some(inner) = entry.upgrade() else {
                return false;
            };
            if Arc::ptr_eq(&inner.config.store, store) {
                matched.push(Runtime { inner });
            }
            true
        });
        matched
    };
    for runtime in runtimes {
        runtime.note_progress_from(session, call_id, source);
    }
}

impl Runtime {
    /// Report progress for a session and optional tool call to the observer.
    ///
    /// Throttled to at most one engine heartbeat per second per source, with
    /// no database writes. Progress updates the matching running strip(s) and
    /// the root's global activity clock, and starts a new repair-ladder epoch
    /// for the session/call.
    pub fn note_progress(&self, session_id: &str, call_id: Option<&str>) {
        self.note_progress_from(session_id, call_id, "progress");
    }

    pub(crate) fn note_progress_from(&self, session_id: &str, call_id: Option<&str>, source: &str) {
        if session_id.is_empty() {
            return;
        }
        let now = process_mono_ms();
        let key = format!(
            "{source}\u{1f}{session_id}\u{1f}{}",
            call_id.unwrap_or_default()
        );
        let ancestors = {
            let mut state = self.inner.liveness.lock().expect("liveness");
            let prev = state.last_progress.get(session_id).copied().unwrap_or(0);
            if now > prev {
                state.last_progress.insert(session_id.to_owned(), now);
            }
            let ancestors = state.links_for(session_id);
            for ancestor in &ancestors {
                if ancestor != session_id {
                    let aprev = state.last_progress.get(ancestor).copied().unwrap_or(0);
                    if now > aprev {
                        state.last_progress.insert(ancestor.clone(), now);
                    }
                }
            }
            if !state.allow(&key, now) {
                return;
            }
            state.note_epoch(session_id, call_id);
            ancestors
        };
        let Some(host) = self.observer_host() else {
            return;
        };
        host.engine.note_progress(session_id, call_id);
        for ancestor in ancestors {
            if ancestor != session_id {
                host.engine.note_ancestor_progress(&ancestor);
            }
        }
    }

    /// Clear runtime-side repair ladder bookkeeping (`attempts` and duplicate
    /// destructive suppression) for a specific root tree when an operator
    /// resets that root's observer budget.
    pub fn clear_liveness_ladder_for(&self, sessions: &[String], call_ids: &[String]) {
        self.inner
            .liveness
            .lock()
            .expect("liveness")
            .clear_ladder_for(sessions, call_ids);
    }

    /// Clear runtime-side repair ladder bookkeeping globally.
    pub fn clear_liveness_ladder(&self) {
        self.inner.liveness.lock().expect("liveness").clear_ladder();
    }

    /// Monotonic timestamp (`process_mono_ms`) of the most recent recorded
    /// progress heartbeat for `session_id`, independent of whether the observer
    /// engine is attached.
    #[must_use]
    pub fn last_progress_mono_ms(&self, session_id: &str) -> Option<i64> {
        self.inner
            .liveness
            .lock()
            .expect("liveness")
            .last_progress
            .get(session_id)
            .copied()
    }

    /// Elapsed duration since the most recent progress heartbeat for `session_id`.
    #[must_use]
    pub(crate) fn last_progress_age(&self, session_id: &str) -> Option<std::time::Duration> {
        let last = self.last_progress_mono_ms(session_id)?;
        let elapsed_ms = process_mono_ms().saturating_sub(last).max(0);
        Some(std::time::Duration::from_millis(
            u64::try_from(elapsed_ms).unwrap_or(u64::MAX),
        ))
    }

    /// Cache the logical ancestors of `session` once per process so child
    /// activity propagates to the parent/coordinator strip without a database
    /// read on the heartbeat path.
    pub(crate) async fn prime_progress_links(&self, session: &str) {
        if self
            .inner
            .liveness
            .lock()
            .expect("liveness")
            .has_links(session)
        {
            return;
        }
        let links = match self.inner.config.store.session_node(session).await {
            Ok(Some(node)) => {
                let mut links = Vec::new();
                for candidate in [
                    node.parent_id,
                    node.peer_id,
                    node.coordinator_id,
                    Some(node.root_id),
                ] {
                    if let Some(id) = candidate
                        && id != session
                        && !links.iter().any(|existing| existing == &id)
                    {
                        links.push(id);
                    }
                }
                links
            }
            _ => Vec::new(),
        };
        self.inner
            .liveness
            .lock()
            .expect("liveness")
            .set_links(session, links);
    }
}
