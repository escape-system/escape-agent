use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use ignore::WalkState;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};

pub const DEFAULT_LIMIT: usize = 100;
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const LOCAL_HEAP_LIMIT: usize = 4_096;

#[derive(Debug, Default, Clone, Copy)]
pub struct GlobTool;

/// Sort order for [`find_entries_parallel`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GlobSortBy {
    Path,
    Mtime,
}

impl GlobSortBy {
    fn parse(raw: Option<&str>) -> Result<Self, ToolError> {
        match raw {
            None | Some("path") => Ok(Self::Path),
            Some("mtime") => Ok(Self::Mtime),
            Some(other) => Err(ToolError::new(format!(
                "Invalid arguments: unsupported `sort_by` '{other}' (expected 'path' or 'mtime')"
            ))),
        }
    }
}

/// Options for [`find_entries_parallel`].
#[derive(Debug, Clone)]
pub struct FindOptions<'a> {
    pub root: &'a Path,
    pub directory: &'a Path,
    pub pattern: &'a str,
    pub exclude: Option<&'a str>,
    pub hidden: bool,
    pub no_ignore: bool,
    pub include_dirs: bool,
    pub max_depth: Option<usize>,
    pub sort_by: GlobSortBy,
    pub limit: usize,
    pub cancel: Option<&'a CancellationToken>,
}

/// Result returned by [`find_entries_parallel`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindResult {
    pub entries: Vec<String>,
    pub total: usize,
    pub truncated: bool,
}

#[derive(Debug, Eq, PartialEq)]
struct PathItem(String);

impl Ord for PathItem {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.cmp(&other.0)
    }
}

impl PartialOrd for PathItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug, Eq, PartialEq)]
struct MtimeItem {
    mtime: SystemTime,
    display: String,
}

// Max-heap ordering puts the *worst* entry (oldest mtime, or lexicographically
// largest path on ties) at the top so `into_sorted_vec()` yields newest-first.
impl Ord for MtimeItem {
    fn cmp(&self, other: &Self) -> Ordering {
        other
            .mtime
            .cmp(&self.mtime)
            .then_with(|| self.display.cmp(&other.display))
    }
}

impl PartialOrd for MtimeItem {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

#[derive(Debug)]
enum TopK {
    Path {
        limit: usize,
        heap: BinaryHeap<PathItem>,
    },
    Mtime {
        limit: usize,
        heap: BinaryHeap<MtimeItem>,
    },
}

impl TopK {
    fn new(sort_by: GlobSortBy, limit: usize) -> Self {
        let cap = limit.min(LOCAL_HEAP_LIMIT);
        match sort_by {
            GlobSortBy::Path => Self::Path {
                limit,
                heap: BinaryHeap::with_capacity(cap),
            },
            GlobSortBy::Mtime => Self::Mtime {
                limit,
                heap: BinaryHeap::with_capacity(cap),
            },
        }
    }

    fn push_path(&mut self, display: String) {
        if let Self::Path { limit, heap } = self {
            push_bounded(heap, *limit, PathItem(display));
        }
    }

    fn push_mtime(&mut self, mtime: SystemTime, display: String) {
        if let Self::Mtime { limit, heap } = self {
            push_bounded(heap, *limit, MtimeItem { mtime, display });
        }
    }

    fn merge(&mut self, other: Self) {
        match (self, other) {
            (Self::Path { limit, heap }, Self::Path { heap: other, .. }) => {
                for item in other {
                    push_bounded(heap, *limit, item);
                }
            }
            (Self::Mtime { limit, heap }, Self::Mtime { heap: other, .. }) => {
                for item in other {
                    push_bounded(heap, *limit, item);
                }
            }
            _ => {}
        }
    }

    fn into_sorted(self) -> Vec<String> {
        match self {
            Self::Path { heap, .. } => heap.into_sorted_vec().into_iter().map(|i| i.0).collect(),
            Self::Mtime { heap, .. } => heap
                .into_sorted_vec()
                .into_iter()
                .map(|i| i.display)
                .collect(),
        }
    }
}

fn push_bounded<T: Ord>(heap: &mut BinaryHeap<T>, limit: usize, item: T) {
    if limit == 0 {
        return;
    }
    if heap.len() < limit {
        heap.push(item);
        return;
    }
    if let Some(mut worst) = heap.peek_mut()
        && item < *worst
    {
        *worst = item;
    }
}

struct WorkerAccumulator {
    sort_by: GlobSortBy,
    local_total: usize,
    local_top: Option<TopK>,
    shared_total: Arc<AtomicUsize>,
    shared_top: Arc<Mutex<TopK>>,
}

impl WorkerAccumulator {
    fn new(
        sort_by: GlobSortBy,
        limit: usize,
        shared_total: Arc<AtomicUsize>,
        shared_top: Arc<Mutex<TopK>>,
    ) -> Self {
        let local_top = (limit > 0 && limit <= LOCAL_HEAP_LIMIT).then(|| TopK::new(sort_by, limit));
        Self {
            sort_by,
            local_total: 0,
            local_top,
            shared_total,
            shared_top,
        }
    }

    fn record(&mut self, display: String, mtime: SystemTime) {
        self.local_total += 1;
        if let Some(local) = self.local_top.as_mut() {
            match self.sort_by {
                GlobSortBy::Path => local.push_path(display),
                GlobSortBy::Mtime => local.push_mtime(mtime, display),
            }
        } else if let Ok(mut shared) = self.shared_top.lock() {
            match self.sort_by {
                GlobSortBy::Path => shared.push_path(display),
                GlobSortBy::Mtime => shared.push_mtime(mtime, display),
            }
        }
    }
}

impl Drop for WorkerAccumulator {
    fn drop(&mut self) {
        if self.local_total > 0 {
            self.shared_total
                .fetch_add(self.local_total, AtomicOrdering::Relaxed);
        }
        if let Some(local) = self.local_top.take()
            && let Ok(mut shared) = self.shared_top.lock()
        {
            shared.merge(local);
        }
    }
}

/// Parallel file/directory finder backed by `ignore::WalkBuilder::build_parallel()`
/// and a bounded top-K heap (O(limit) memory) with an exact `total` count.
pub fn find_entries_parallel(opts: &FindOptions<'_>) -> Result<FindResult, String> {
    if opts.cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err("Tool execution cancelled".to_string());
    }
    let matcher = util::PathGlob::new(opts.pattern)?;
    let exclude = opts.exclude.map(util::PathGlob::new).transpose()?;
    let mut builder = ignore::WalkBuilder::new(opts.root);
    builder
        .threads(util::walk_threads())
        .standard_filters(!opts.no_ignore)
        .hidden(!opts.hidden)
        .follow_links(false)
        .max_depth(opts.max_depth)
        .filter_entry(|entry| {
            let name = entry.file_name();
            if name == std::ffi::OsStr::new(".git") {
                return false;
            }
            if entry.depth() > 0
                && name == std::ffi::OsStr::new("tool-output")
                && entry
                    .path()
                    .parent()
                    .and_then(Path::file_name)
                    .is_some_and(|p| {
                        p == std::ffi::OsStr::new(".escape-agent")
                            || p == std::ffi::OsStr::new(".opencode")
                    })
            {
                return false;
            }
            true
        });

    let shared_total = Arc::new(AtomicUsize::new(0));
    let shared_top = Arc::new(Mutex::new(TopK::new(opts.sort_by, opts.limit)));
    let root = opts.root;
    let directory = opts.directory;
    let include_dirs = opts.include_dirs;
    let sort_by = opts.sort_by;
    let limit = opts.limit;
    let cancel = opts.cancel;

    let matcher = &matcher;
    let exclude = exclude.as_ref();

    builder.build_parallel().run(|| {
        let mut acc = WorkerAccumulator::new(
            sort_by,
            limit,
            Arc::clone(&shared_total),
            Arc::clone(&shared_top),
        );
        Box::new(move |entry| {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                return WalkState::Quit;
            }
            let Ok(entry) = entry else {
                return WalkState::Continue;
            };
            let Some(file_type) = entry.file_type() else {
                return WalkState::Continue;
            };
            let is_file = file_type.is_file();
            let is_dir = include_dirs && file_type.is_dir();
            if !is_file && !is_dir {
                return WalkState::Continue;
            }
            let path = entry.path();
            if crate::sandbox::is_protected_secret_path(path) {
                return WalkState::Continue;
            }
            let relative_to_root = path.strip_prefix(root).unwrap_or(path);
            let relative = util::slash(relative_to_root);
            if relative.is_empty() {
                return WalkState::Continue;
            }
            if !matcher.is_match(&relative) || exclude.is_some_and(|exc| exc.is_match(&relative)) {
                return WalkState::Continue;
            }
            let mtime = if sort_by == GlobSortBy::Mtime && limit > 0 {
                entry
                    .metadata()
                    .ok()
                    .and_then(|meta| meta.modified().ok())
                    .unwrap_or(SystemTime::UNIX_EPOCH)
            } else {
                SystemTime::UNIX_EPOCH
            };
            let mut display = if limit > 0 {
                util::relative_display(directory, path)
            } else {
                String::new()
            };
            if is_dir && limit > 0 && !display.ends_with('/') {
                display.push('/');
            }
            acc.record(display, mtime);
            WalkState::Continue
        })
    });

    if opts.cancel.is_some_and(CancellationToken::is_cancelled) {
        return Err("Tool execution cancelled".to_string());
    }
    let total = shared_total.load(AtomicOrdering::Relaxed);
    let truncated = total > opts.limit;
    let entries = shared_top
        .lock()
        .map_err(|_| "Glob accumulator lock poisoned".to_string())?
        .replace_empty(sort_by)
        .into_sorted();
    Ok(FindResult {
        entries,
        total,
        truncated,
    })
}

impl TopK {
    fn replace_empty(&mut self, sort_by: GlobSortBy) -> Self {
        std::mem::replace(self, Self::new(sort_by, 0))
    }
}
