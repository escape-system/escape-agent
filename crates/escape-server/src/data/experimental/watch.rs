use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use axum::Json;
use axum::extract::rejection::{JsonRejection, QueryRejection};
use axum::extract::{Extension, Query, State};
use axum::http::HeaderMap;
use axum::response::Response;
use escape_types::{EventEnvelope, EventLocation};
use serde::Deserialize;
use serde_json::json;
use tokio::sync::broadcast;

use crate::AppState;
use crate::data::fs;
use crate::data::location;
use crate::data::session::LocationQuery;
use crate::data::{no_content, query_error, schema_error};
use crate::error::ErrorResponse;

/// One poll tick when the integrator uses [`super::routes::routes`].
pub(super) const DEFAULT_WATCH_INTERVAL: Duration = Duration::from_secs(1);
/// Upper bound on concurrent watches per location (mirrors upstream).
const MAX_WATCHES: usize = 256;
/// Upper bound on watch tasks across the process, so many locations cannot
/// multiply the per-location limit without bound.
const MAX_TOTAL_WATCHES: usize = 1024;

/// Interval handed to the watch handlers through an extension layer.
#[derive(Debug, Clone, Copy)]
pub(super) struct WatchConfig {
    pub(super) interval: Duration,
}

/// `POST /api/experimental/fs/watch`
///
/// Registers a polling watcher for one file inside the request location. The
/// registry is process-wide and bounded per location; each registration owns
/// exactly one task, cancelled by `DELETE` or by eviction.
pub(super) async fn watch_file(
    State(state): State<AppState>,
    Extension(config): Extension<WatchConfig>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    payload: Result<Json<WatchBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let Json(body) = payload.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = fs::canonical_root(&resolved)?;
    let target = fs::confined(&root, &body.path)?;
    let meta = tokio::fs::metadata(&target)
        .await
        .map_err(|_| ErrorResponse::from(fs::file_not_found(&body.path)))?;
    if !meta.is_file() {
        return Err(ErrorResponse::from(fs::file_not_found(&body.path)));
    }

    let key = WatchKey {
        location: resolved.directory.clone(),
        file: target.clone(),
    };
    register(
        key,
        config.interval,
        state.bus().clone(),
        resolved.event(),
        fs::display_path(&target),
    );
    Ok(no_content())
}

/// `DELETE /api/experimental/fs/watch`
pub(super) async fn unwatch_file(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<LocationQuery>, QueryRejection>,
    payload: Result<Json<WatchBody>, JsonRejection>,
) -> Result<Response, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let Json(body) = payload.map_err(|error| ErrorResponse::from(schema_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = fs::canonical_root(&resolved)?;
    let target = fs::confined_target(&root, &body.path)?;
    let key = WatchKey {
        location: resolved.directory.clone(),
        file: target,
    };
    let entry = lock_registry().entries.remove(&key);
    if let Some(entry) = entry {
        entry.handle.abort();
    }
    Ok(no_content())
}

/// `fs/watch` body.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct WatchBody {
    path: String,
}

/// One watcher registration, keyed by location and canonical file.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct WatchKey {
    location: String,
    file: PathBuf,
}

/// The task plus its registration order, used for bounded eviction.
#[derive(Debug)]
struct WatchEntry {
    sequence: u64,
    handle: tokio::task::JoinHandle<()>,
}

/// Process-wide watch registry (upstream keeps its watcher global too).
#[derive(Debug, Default)]
struct WatchRegistry {
    entries: HashMap<WatchKey, WatchEntry>,
    sequence: u64,
}

fn registry() -> &'static Mutex<WatchRegistry> {
    static REGISTRY: LazyLock<Mutex<WatchRegistry>> =
        LazyLock::new(|| Mutex::new(WatchRegistry::default()));
    &REGISTRY
}

fn lock_registry() -> std::sync::MutexGuard<'static, WatchRegistry> {
    registry()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Register (or refresh) a watch, evicting the oldest registration for this
/// location when the per-location bound is reached.
fn register(
    key: WatchKey,
    interval: Duration,
    bus: broadcast::Sender<Arc<EventEnvelope>>,
    location: EventLocation,
    file: String,
) {
    let target = key.file.clone();
    let mut registry = lock_registry();
    registry.sequence += 1;
    let sequence = registry.sequence;
    if let Some(entry) = registry.entries.get_mut(&key) {
        entry.sequence = sequence;
        return;
    }

    let same_location = registry
        .entries
        .iter()
        .filter(|(candidate, _)| candidate.location == key.location)
        .count();
    let over_total = registry.entries.len() >= MAX_TOTAL_WATCHES;
    if over_total || same_location >= MAX_WATCHES {
        let oldest = registry
            .entries
            .iter()
            .filter(|(candidate, _)| over_total || candidate.location == key.location)
            .min_by_key(|(_, entry)| entry.sequence)
            .map(|(candidate, _)| candidate.clone());
        if let Some(oldest) = oldest
            && let Some(entry) = registry.entries.remove(&oldest)
        {
            entry.handle.abort();
        }
    }

    let initial = signature_now(&target);
    let handle = tokio::spawn(poll_watch(interval, bus, location, file, target, initial));
    registry
        .entries
        .insert(key, WatchEntry { sequence, handle });
}

/// Poll one file until the task is aborted, publishing on real transitions.
async fn poll_watch(
    interval: Duration,
    bus: broadcast::Sender<Arc<EventEnvelope>>,
    location: EventLocation,
    file: String,
    target: PathBuf,
    initial: Option<(u64, u64)>,
) {
    let mut last = initial;
    let mut ticker = tokio::time::interval(interval);
    ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    // The first tick fires immediately; the baseline was taken at registration.
    ticker.tick().await;
    loop {
        ticker.tick().await;
        let current = signature(&target).await;
        if current == last {
            continue;
        }
        let event = match (last, current) {
            (Some(_), None) => "unlink",
            (None, Some(_)) => "add",
            _ => "change",
        };
        let mut envelope =
            EventEnvelope::now("filesystem.changed", json!({"file": file, "event": event}));
        envelope.location = Some(location.clone());
        let _ = bus.send(Arc::new(envelope));
        last = current;
    }
}

/// `(mtime in milliseconds, size)` used to detect a file transition.
async fn signature(path: &Path) -> Option<(u64, u64)> {
    let meta = tokio::fs::metadata(path).await.ok()?;
    signature_of(&meta)
}

fn signature_now(path: &Path) -> Option<(u64, u64)> {
    let meta = std::fs::metadata(path).ok()?;
    signature_of(&meta)
}

fn signature_of(meta: &std::fs::Metadata) -> Option<(u64, u64)> {
    if !meta.is_file() {
        return None;
    }
    let modified = meta.modified().ok()?;
    let millis = modified.duration_since(UNIX_EPOCH).ok()?.as_millis();
    Some((u64::try_from(millis).unwrap_or(u64::MAX), meta.len()))
}
