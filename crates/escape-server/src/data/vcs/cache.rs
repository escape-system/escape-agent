//! Per-`AppState` VCS metadata and snapshot cache backed by `.git/` file stamps.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, UNIX_EPOCH};

use escape_types::ApiError;
use serde_json::Value;

use crate::AppState;

use super::git::{DefaultBranch, current_branch, default_branch, repository_root};

const MAX_CACHE_ENTRIES: usize = 64;
const ROOT_CACHE_TTL: Duration = Duration::from_secs(5);
const BRANCH_CACHE_TTL: Duration = Duration::from_secs(5);
const STATUS_CACHE_TTL: Duration = Duration::from_secs(2);

const OP_MERGE: u8 = 1 << 0;
const OP_REBASE: u8 = 1 << 1;
const OP_CHERRY_PICK: u8 = 1 << 2;
const OP_REVERT: u8 = 1 << 3;
const OP_BISECT: u8 = 1 << 4;

/// Lightweight snapshot of the `.git/` metadata files tracked by both the
/// background watcher and the HTTP read cache.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(super) struct GitStamp {
    pub(super) head: Option<String>,
    pub(super) index: Option<(u64, u128)>,
    pub(super) packed_refs: Option<(u64, u128)>,
    pub(super) op_flags: u8,
}

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime))
}

pub(super) fn dir_mtime(path: &Path) -> Option<u128> {
    std::fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()
        .map(|d| d.as_nanos())
}

pub(super) fn snapshot(git_dir: &Path) -> GitStamp {
    let mut op_flags = 0_u8;
    if git_dir.join("MERGE_HEAD").exists() {
        op_flags |= OP_MERGE;
    }
    if git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists() {
        op_flags |= OP_REBASE;
    }
    if git_dir.join("CHERRY_PICK_HEAD").exists() {
        op_flags |= OP_CHERRY_PICK;
    }
    if git_dir.join("REVERT_HEAD").exists() {
        op_flags |= OP_REVERT;
    }
    if git_dir.join("BISECT_LOG").exists() {
        op_flags |= OP_BISECT;
    }
    GitStamp {
        head: std::fs::read_to_string(git_dir.join("HEAD")).ok(),
        index: file_stamp(&git_dir.join("index")),
        packed_refs: file_stamp(&git_dir.join("packed-refs")),
        op_flags,
    }
}

pub(super) fn resolve_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let raw = content.trim().strip_prefix("gitdir:")?.trim();
    let candidate = PathBuf::from(raw);
    Some(if candidate.is_absolute() {
        candidate
    } else {
        root.join(candidate)
    })
}

/// Extract the branch name from `.git/HEAD` content without spawning `git`.
pub(super) fn branch_from_head(head: Option<&str>) -> Option<String> {
    let raw = head?.trim();
    let reference = raw.strip_prefix("ref:")?.trim();
    let branch = reference.strip_prefix("refs/heads/")?;
    (!branch.is_empty()).then(|| branch.to_owned())
}

pub(super) async fn snapshot_for_root(root: &Path) -> Option<GitStamp> {
    let root = root.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let git_dir = resolve_git_dir(&root)?;
        Some(snapshot(&git_dir))
    })
    .await
    .ok()
    .flatten()
}

#[derive(Debug, Clone)]
struct CachedRoot {
    root: Option<PathBuf>,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedBranch {
    stamp: GitStamp,
    branch: Option<String>,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedDefaultBranch {
    stamp: GitStamp,
    branch: Option<DefaultBranch>,
    cached_at: Instant,
}

#[derive(Debug, Clone)]
struct CachedStatus {
    root: PathBuf,
    stamp: GitStamp,
    dir_mtime: Option<u128>,
    cached_at: Instant,
    data: Value,
}

#[derive(Debug, Clone)]
struct CachedSummary {
    stamp: GitStamp,
    dir_mtime: Option<u128>,
    cached_at: Instant,
    data: Value,
}

/// Bounded per-`AppState` cache for VCS discovery, branch refs, status, and summary.
#[derive(Debug, Default)]
pub(crate) struct VcsCache {
    roots: Mutex<HashMap<PathBuf, CachedRoot>>,
    branches: Mutex<HashMap<PathBuf, CachedBranch>>,
    default_branches: Mutex<HashMap<PathBuf, CachedDefaultBranch>>,
    statuses: Mutex<HashMap<PathBuf, CachedStatus>>,
    summaries: Mutex<HashMap<PathBuf, CachedSummary>>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn prune_insert<K, V>(map: &mut HashMap<K, V>, key: K, value: V, is_fresh: impl Fn(&V) -> bool)
where
    K: Eq + std::hash::Hash,
{
    if map.len() >= MAX_CACHE_ENTRIES {
        map.retain(|_, v| is_fresh(v));
        if map.len() >= MAX_CACHE_ENTRIES {
            map.clear();
        }
    }
    map.insert(key, value);
}

impl VcsCache {
    pub(super) fn invalidate_root(&self, root: &Path) {
        lock(&self.roots).retain(|_, entry| entry.root.as_deref() != Some(root));
        lock(&self.branches).remove(root);
        lock(&self.default_branches).remove(root);
        lock(&self.statuses).retain(|_, entry| entry.root != root);
        lock(&self.summaries).remove(root);
    }

    pub(super) fn invalidate_dir(&self, directory: &Path) {
        lock(&self.roots).remove(directory);
        lock(&self.statuses).remove(directory);
    }

    pub(super) fn get_status(
        &self,
        directory: &Path,
        root: &Path,
        stamp: &GitStamp,
        mtime: Option<u128>,
    ) -> Option<Value> {
        let now = Instant::now();
        let guard = lock(&self.statuses);
        let entry = guard.get(directory)?;
        (entry.root == root
            && entry.stamp == *stamp
            && entry.dir_mtime == mtime
            && now.saturating_duration_since(entry.cached_at) < STATUS_CACHE_TTL)
            .then(|| entry.data.clone())
    }

    pub(super) fn put_status(
        &self,
        directory: &Path,
        root: &Path,
        stamp: GitStamp,
        mtime: Option<u128>,
        data: Value,
    ) {
        let now = Instant::now();
        let mut guard = lock(&self.statuses);
        prune_insert(
            &mut guard,
            directory.to_path_buf(),
            CachedStatus {
                root: root.to_path_buf(),
                stamp,
                dir_mtime: mtime,
                cached_at: now,
                data,
            },
            |entry| now.saturating_duration_since(entry.cached_at) < STATUS_CACHE_TTL,
        );
    }

    pub(super) fn get_summary(
        &self,
        root: &Path,
        stamp: &GitStamp,
        mtime: Option<u128>,
    ) -> Option<Value> {
        let now = Instant::now();
        let guard = lock(&self.summaries);
        let entry = guard.get(root)?;
        (entry.stamp == *stamp
            && entry.dir_mtime == mtime
            && now.saturating_duration_since(entry.cached_at) < STATUS_CACHE_TTL)
            .then(|| entry.data.clone())
    }

    pub(super) fn put_summary(
        &self,
        root: &Path,
        stamp: GitStamp,
        mtime: Option<u128>,
        data: Value,
    ) {
        let now = Instant::now();
        let mut guard = lock(&self.summaries);
        prune_insert(
            &mut guard,
            root.to_path_buf(),
            CachedSummary {
                stamp,
                dir_mtime: mtime,
                cached_at: now,
                data,
            },
            |entry| now.saturating_duration_since(entry.cached_at) < STATUS_CACHE_TTL,
        );
    }
}

/// Cached repository root lookup; checks `.git` marker existence so external
/// `git init` or `.git` removal is observed immediately.
pub(super) async fn cached_repository_root(
    state: &AppState,
    directory: &Path,
) -> Result<Option<PathBuf>, ApiError> {
    let now = Instant::now();
    let cached = lock(&state.vcs_cache().roots)
        .get(directory)
        .cloned()
        .filter(|entry| now.saturating_duration_since(entry.cached_at) < ROOT_CACHE_TTL);
    if let Some(entry) = cached {
        let marker_matches = match &entry.root {
            Some(root) => tokio::fs::try_exists(root.join(".git"))
                .await
                .unwrap_or(false),
            None => !tokio::fs::try_exists(directory.join(".git"))
                .await
                .unwrap_or(false),
        };
        if marker_matches {
            return Ok(entry.root);
        }
    }
    let root = repository_root(directory).await?;
    let mut guard = lock(&state.vcs_cache().roots);
    prune_insert(
        &mut guard,
        directory.to_path_buf(),
        CachedRoot {
            root: root.clone(),
            cached_at: Instant::now(),
        },
        |entry| now.saturating_duration_since(entry.cached_at) < ROOT_CACHE_TTL,
    );
    Ok(root)
}

/// Current branch name, reading `.git/HEAD` directly via [`GitStamp`] and
/// falling back to `git symbolic-ref` only if the gitdir cannot be resolved.
pub(super) async fn cached_current_branch(
    state: &AppState,
    root: &Path,
) -> Result<Option<String>, ApiError> {
    let Some(stamp) = snapshot_for_root(root).await else {
        return current_branch(root).await;
    };
    let now = Instant::now();
    {
        let guard = lock(&state.vcs_cache().branches);
        if let Some(entry) = guard.get(root)
            && entry.stamp == stamp
            && now.saturating_duration_since(entry.cached_at) < BRANCH_CACHE_TTL
        {
            return Ok(entry.branch.clone());
        }
    }
    let branch = branch_from_head(stamp.head.as_deref());
    let mut guard = lock(&state.vcs_cache().branches);
    prune_insert(
        &mut guard,
        root.to_path_buf(),
        CachedBranch {
            stamp,
            branch: branch.clone(),
            cached_at: now,
        },
        |entry| now.saturating_duration_since(entry.cached_at) < BRANCH_CACHE_TTL,
    );
    Ok(branch)
}

/// Cached default-branch resolution keyed by `(repo_root, GitStamp)` + short TTL.
pub(super) async fn cached_default_branch(
    state: &AppState,
    root: &Path,
) -> Result<Option<DefaultBranch>, ApiError> {
    let stamp = snapshot_for_root(root).await;
    let now = Instant::now();
    if let Some(ref current_stamp) = stamp {
        let guard = lock(&state.vcs_cache().default_branches);
        if let Some(entry) = guard.get(root)
            && entry.stamp == *current_stamp
            && now.saturating_duration_since(entry.cached_at) < BRANCH_CACHE_TTL
        {
            return Ok(entry.branch.clone());
        }
    }
    let branch = default_branch(root).await?;
    if let Some(current_stamp) = stamp {
        let mut guard = lock(&state.vcs_cache().default_branches);
        prune_insert(
            &mut guard,
            root.to_path_buf(),
            CachedDefaultBranch {
                stamp: current_stamp,
                branch: branch.clone(),
                cached_at: now,
            },
            |entry| now.saturating_duration_since(entry.cached_at) < BRANCH_CACHE_TTL,
        );
    }
    Ok(branch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn branch_from_head_parses_symbolic_refs_only() {
        assert_eq!(
            branch_from_head(Some("ref: refs/heads/main\n")),
            Some("main".to_owned())
        );
        assert_eq!(
            branch_from_head(Some("ref: refs/heads/feat/cache")),
            Some("feat/cache".to_owned())
        );
        assert_eq!(
            branch_from_head(Some("0123456789abcdef0123456789abcdef01234567\n")),
            None
        );
        assert_eq!(branch_from_head(None), None);
    }

    #[test]
    fn vcs_cache_status_and_summary_respect_stamp_and_invalidation() {
        let cache = VcsCache::default();
        let root = Path::new("/repo");
        let dir = Path::new("/repo/sub");
        let stamp = GitStamp {
            head: Some("ref: refs/heads/main\n".to_owned()),
            ..GitStamp::default()
        };
        cache.put_status(dir, root, stamp.clone(), Some(10), serde_json::json!([1]));
        cache.put_summary(
            root,
            stamp.clone(),
            Some(10),
            serde_json::json!({"ok": true}),
        );

        assert_eq!(
            cache.get_status(dir, root, &stamp, Some(10)),
            Some(serde_json::json!([1]))
        );
        assert_eq!(cache.get_status(dir, root, &stamp, Some(11)), None);
        assert_eq!(
            cache.get_summary(root, &stamp, Some(10)),
            Some(serde_json::json!({"ok": true}))
        );

        let mut other = stamp.clone();
        other.index = Some((1, 2));
        assert_eq!(cache.get_summary(root, &other, Some(10)), None);

        cache.invalidate_root(root);
        assert_eq!(cache.get_status(dir, root, &stamp, Some(10)), None);
        assert_eq!(cache.get_summary(root, &stamp, Some(10)), None);
    }
}
