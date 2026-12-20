//! Bounded `RwLock` LRU static asset cache and canonical path resolution.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, RwLock};
use std::time::UNIX_EPOCH;

use axum::body::Bytes;
use axum::http::HeaderValue;

/// Maximum individual file size retained in [`StaticCache`] (2 MiB — covers
/// `ghostty-web` ~1.4 MiB and Nerd Fonts ~1.1 MiB).
pub(super) const MAX_CACHED_FILE_BYTES: usize = 2 * 1024 * 1024;
/// Maximum combined byte budget for cached raw + gzip + br bodies (24 MiB).
const MAX_CACHE_TOTAL_BYTES: usize = 24 * 1024 * 1024;
/// Skip LRU write-lock promotion while cache occupancy is below 80%.
const LRU_TOUCH_HIGH_WATER_BYTES: usize = MAX_CACHE_TOTAL_BYTES * 4 / 5;
/// Maximum resolved path hints retained for fast lookup.
const MAX_PATH_HINTS: usize = 1024;
/// Minimum body size before pre-compressing with gzip (matches `CompressionLayer`).
pub(super) const GZIP_THRESHOLD_BYTES: usize = 1024;

#[derive(Debug, Clone)]
pub(super) struct CachedStatic {
    pub(super) len: u64,
    pub(super) modified_nanos: Option<u128>,
    pub(super) immutable: bool,
    pub(super) compressible: bool,
    pub(super) etag: HeaderValue,
    pub(super) content_type: HeaderValue,
    pub(super) cache_control: &'static str,
    pub(super) raw: Bytes,
    pub(super) gzip: Option<Bytes>,
    pub(super) brotli: Option<Bytes>,
}

impl CachedStatic {
    fn byte_size(&self) -> usize {
        self.raw.len()
            + self.gzip.as_ref().map_or(0, Bytes::len)
            + self.brotli.as_ref().map_or(0, Bytes::len)
    }
}

#[derive(Debug, Default)]
struct CacheInner {
    canonical_dist: Option<(PathBuf, PathBuf)>,
    path_hints: HashMap<String, PathBuf>,
    path_hint_order: VecDeque<String>,
    dir_sidecars: HashMap<PathBuf, (Option<u128>, bool)>,
    entries: HashMap<PathBuf, Arc<CachedStatic>>,
    entry_order: VecDeque<PathBuf>,
    total_bytes: usize,
}

impl CacheInner {
    fn insert_hint(&mut self, key: String, file: PathBuf) {
        if self.path_hints.contains_key(&key) {
            return;
        }
        while self.path_hints.len() >= MAX_PATH_HINTS {
            if let Some(old) = self.path_hint_order.pop_front() {
                self.path_hints.remove(&old);
            } else {
                break;
            }
        }
        self.path_hint_order.push_back(key.clone());
        self.path_hints.insert(key, file);
    }

    fn touch_lru(&mut self, file: &Path) {
        if self.entry_order.back().is_some_and(|p| p == file) {
            return;
        }
        if let Some(pos) = self.entry_order.iter().position(|p| p == file)
            && let Some(moved) = self.entry_order.remove(pos)
        {
            self.entry_order.push_back(moved);
        }
    }

    fn insert_entry(&mut self, file: PathBuf, entry: Arc<CachedStatic>) {
        let size = entry.byte_size();
        if size > MAX_CACHE_TOTAL_BYTES {
            return;
        }
        if let Some(old) = self.entries.remove(&file) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_size());
            if let Some(pos) = self.entry_order.iter().position(|p| p == &file) {
                self.entry_order.remove(pos);
            }
        }
        while self.total_bytes.saturating_add(size) > MAX_CACHE_TOTAL_BYTES {
            let Some(evict) = self.entry_order.pop_front() else {
                break;
            };
            if let Some(removed) = self.entries.remove(&evict) {
                self.total_bytes = self.total_bytes.saturating_sub(removed.byte_size());
            }
        }
        self.total_bytes = self.total_bytes.saturating_add(size);
        self.entry_order.push_back(file.clone());
        self.entries.insert(file, entry);
    }

    fn remove_entry(&mut self, file: &Path) {
        if let Some(old) = self.entries.remove(file) {
            self.total_bytes = self.total_bytes.saturating_sub(old.byte_size());
            if let Some(pos) = self.entry_order.iter().position(|p| p == file) {
                self.entry_order.remove(pos);
            }
        }
    }
}

/// Bounded in-memory static asset cache owned by [`AppState`](crate::AppState).
#[derive(Debug, Default)]
pub(crate) struct StaticCache {
    inner: RwLock<CacheInner>,
    approx_bytes: AtomicUsize,
}

impl StaticCache {
    pub(super) fn get_immutable(&self, relative: &str) -> Option<Arc<CachedStatic>> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .path_hints
            .get(relative)
            .and_then(|file| guard.entries.get(file).filter(|e| e.immutable).cloned())
    }

    pub(super) fn get_fresh(
        &self,
        file: &Path,
        stamp: (u64, Option<u128>),
    ) -> Option<Arc<CachedStatic>> {
        let guard = self
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .entries
            .get(file)
            .filter(|entry| entry.len == stamp.0 && entry.modified_nanos == stamp.1)
            .cloned()
    }

    pub(super) fn try_touch(&self, file: &Path, immutable: bool) {
        if immutable && self.approx_bytes.load(Ordering::Relaxed) < LRU_TOUCH_HIGH_WATER_BYTES {
            return;
        }
        if let Ok(mut guard) = self.inner.try_write() {
            guard.touch_lru(file);
        }
    }

    pub(super) fn insert(&self, file: PathBuf, entry: Arc<CachedStatic>) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.insert_entry(file, entry);
        self.approx_bytes
            .store(guard.total_bytes, Ordering::Relaxed);
    }

    pub(super) fn evict(&self, file: &Path, relative: &str) {
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.remove_entry(file);
        guard.path_hints.remove(relative);
        self.approx_bytes
            .store(guard.total_bytes, Ordering::Relaxed);
    }

    /// Returns whether `dir` contains any `.br` or `.gz` sidecar file, caching
    /// the directory scan by directory mtime so cold boots skip per-file ENOENT
    /// probes when no sidecars were emitted at build time.
    pub(super) async fn dir_has_sidecars(&self, dir: &Path) -> bool {
        let mtime = tokio::fs::metadata(dir).await.ok().and_then(|meta| {
            meta.modified()
                .ok()
                .and_then(|ts| ts.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_nanos())
        });
        {
            let guard = self
                .inner
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some((cached_mtime, has_sidecars)) = guard.dir_sidecars.get(dir)
                && *cached_mtime == mtime
            {
                return *has_sidecars;
            }
        }
        let dir_owned = dir.to_path_buf();
        let has_sidecars = tokio::task::spawn_blocking(move || {
            let Ok(entries) = std::fs::read_dir(&dir_owned) else {
                return false;
            };
            for entry in entries.flatten() {
                if entry.path().extension().is_some_and(|ext| {
                    ext.eq_ignore_ascii_case("br") || ext.eq_ignore_ascii_case("gz")
                }) {
                    return true;
                }
            }
            false
        })
        .await
        .unwrap_or(false);
        let mut guard = self
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard
            .dir_sidecars
            .insert(dir.to_path_buf(), (mtime, has_sidecars));
        has_sidecars
    }
}

pub(super) enum ResolveOutcome {
    Found(PathBuf, std::fs::Metadata),
    NotFound,
    NotReady,
}

pub(super) fn cache_control_for(relative: &str, file: &Path, is_asset: bool) -> &'static str {
    let is_index = file.file_name().is_some_and(|name| name == "index.html");
    let is_service_worker = file
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name == "sw.js" || name == "registerSW.js");
    if is_index || is_service_worker || !is_asset {
        "no-cache"
    } else if relative.starts_with("assets/") {
        // Shipped fonts under `assets/` are unhashed (e.g. `Inter.ttf`), so
        // serve them with a day-long cache + SWR rather than immutable.
        "public, max-age=86400, stale-while-revalidate=604800"
    } else {
        "public, max-age=31536000, immutable"
    }
}

pub(super) async fn resolve_static_target(
    cache: &StaticCache,
    dist: &Path,
    relative: &str,
    is_asset: bool,
) -> ResolveOutcome {
    let hinted_file = {
        let guard = cache
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.path_hints.get(relative).cloned()
    };

    let had_hint = hinted_file.is_some();
    if let Some(hint) = hinted_file
        && let Ok(meta) = tokio::fs::metadata(&hint).await
        && meta.is_file()
    {
        return ResolveOutcome::Found(hint, meta);
    }

    if had_hint {
        let mut guard = cache
            .inner
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.path_hints.remove(relative);
    }
    let Some(canonical_dist) = canonical_dist_for(cache, dist).await else {
        return ResolveOutcome::NotReady;
    };
    let requested = if relative.is_empty() {
        dist.join("index.html")
    } else {
        dist.join(relative)
    };
    let file = match resolve_within_canonical(&canonical_dist, &requested).await {
        Some(resolved) => resolved,
        None if is_asset => return ResolveOutcome::NotFound,
        None => match resolve_within_canonical(&canonical_dist, &dist.join("index.html")).await {
            Some(index) => index,
            None => return ResolveOutcome::NotReady,
        },
    };
    let Ok(meta) = tokio::fs::metadata(&file).await else {
        return ResolveOutcome::NotFound;
    };
    if !meta.is_file() {
        return ResolveOutcome::NotFound;
    }
    let mut guard = cache
        .inner
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.insert_hint(relative.to_owned(), file.clone());
    ResolveOutcome::Found(file, meta)
}

async fn canonical_dist_for(cache: &StaticCache, dist: &Path) -> Option<PathBuf> {
    {
        let guard = cache
            .inner
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((cached_key, canonical)) = &guard.canonical_dist
            && cached_key == dist
        {
            return Some(canonical.clone());
        }
    }
    let canonical = tokio::fs::canonicalize(dist).await.ok()?;
    let mut guard = cache
        .inner
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.canonical_dist = Some((dist.to_path_buf(), canonical.clone()));
    Some(canonical)
}

async fn resolve_within_canonical(canonical_dist: &Path, candidate: &Path) -> Option<PathBuf> {
    let canonical = tokio::fs::canonicalize(candidate).await.ok()?;
    canonical.starts_with(canonical_dist).then_some(canonical)
}
