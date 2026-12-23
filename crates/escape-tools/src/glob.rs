//! `glob` tool: ripgrep `--files` semantics via the `ignore` crate.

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

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Search file and directory paths using a glob pattern (examples: \"**/*.ts\", \"src/**/*.tsx\"). Prefer over running `find` or `ls` in `shell`. Supports `exclude`, `max_depth`, `include_dirs`, `sort_by` ('path' | 'mtime'), and `limit`."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern to match files against"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search. Defaults to the current working directory."
                },
                "exclude": {
                    "type": "string",
                    "description": "Glob pattern to exclude matching files or paths."
                },
                "hidden": {
                    "type": "boolean",
                    "description": "Include hidden files and directories (defaults to server config `tools.search.include_hidden`, which is `true`)."
                },
                "no_ignore": {
                    "type": "boolean",
                    "description": "Include gitignored paths such as node_modules or build artifacts (defaults to server config `tools.search.include_gitignored`, which is `true`; pass `false` to respect `.gitignore`)."
                },
                "include_dirs": {
                    "type": "boolean",
                    "description": "Include matching directories (suffixed with `/`, default: false)."
                },
                "max_depth": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Maximum directory depth to traverse from `path` (e.g. 1 lists immediate entries; 0 or omitted means unlimited)."
                },
                "sort_by": {
                    "type": "string",
                    "enum": ["path", "mtime"],
                    "description": "Sort results alphabetically by 'path' (default) or newest modified first ('mtime')."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Maximum number of matching files to return (0 or omitted uses default 100)"
                }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let pattern = util::required_string(&input, "pattern")?;
        let search = util::optional_nonempty_string(&input, "path")?.map(str::to_owned);
        let exclude = util::optional_nonempty_string(&input, "exclude")?.map(str::to_owned);
        let hidden = util::optional_bool(&input, "hidden")?
            .unwrap_or_else(crate::search_defaults::include_hidden);
        let no_ignore = util::optional_bool(&input, "no_ignore")?
            .unwrap_or_else(crate::search_defaults::include_gitignored);
        let include_dirs = util::optional_bool(&input, "include_dirs")?.unwrap_or(false);
        let max_depth = util::optional_u64(&input, "max_depth")?
            .filter(|d| *d > 0)
            .map(util::to_usize);
        let sort_by = GlobSortBy::parse(util::optional_nonempty_string(&input, "sort_by")?)?;
        let limit = util::optional_u64(&input, "limit")?
            .filter(|v| *v > 0)
            .map_or(DEFAULT_LIMIT, util::to_usize);

        let display = search.clone().unwrap_or_else(|| ".".to_string());
        let root = util::resolve(ctx, search.as_deref().unwrap_or("."));
        let metadata = fs::metadata(&root).map_err(|_| {
            ToolError::new(util::missing_path_message(
                Some(&ctx.directory),
                &root,
                &display,
                "Search path does not exist",
            ))
        })?;
        if !metadata.is_dir() {
            return Err(ToolError::new(format!(
                "Search path is not a directory: {display}"
            )));
        }

        util::PathGlob::new(&pattern)
            .map_err(|error| ToolError::new(format!("Invalid glob pattern: {error}")))?;
        if let Some(exc) = exclude.as_deref() {
            util::PathGlob::new(exc).map_err(|error| {
                ToolError::new(format!("Invalid exclude glob pattern: {error}"))
            })?;
        }

        let directory = ctx.directory.clone();
        let root_for_task = root.clone();
        let pattern_for_task = pattern.clone();
        let cancel = ctx.cancel.clone();
        let task = tokio::task::spawn_blocking(move || {
            find_entries_parallel(&FindOptions {
                root: &root_for_task,
                directory: &directory,
                pattern: &pattern_for_task,
                exclude: exclude.as_deref(),
                hidden,
                no_ignore,
                include_dirs,
                max_depth,
                sort_by,
                limit,
                cancel: cancel.as_ref(),
            })
        });

        let result = tokio::time::timeout(SEARCH_TIMEOUT, task)
            .await
            .map_err(|_| {
                ToolError::new(format!(
                    "Search timed out after {} seconds. Consider using a more specific path or pattern.",
                    SEARCH_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|error| {
                ToolError::new(format!("Unable to find files matching {pattern}: {error}"))
            })?
            .map_err(|error| {
                if error == "Tool execution cancelled" {
                    ToolError::new(error)
                } else {
                    ToolError::new(format!("Unable to find files matching {pattern}: {error}"))
                }
            })?;

        let count = result.entries.len();
        let mut lines = if result.entries.is_empty() {
            vec!["No files found".to_string()]
        } else {
            result.entries
        };
        if result.truncated {
            lines.push(String::new());
            lines.push(format!(
                "(Results are truncated: showing first {count} of {} matches. Consider using a more specific path, `max_depth`, or `exclude`.)",
                result.total
            ));
        }

        Ok(ToolResult::new(
            Some(lines.join("\n")),
            None,
            Some(json!({"count": count, "total": result.total, "truncated": result.truncated})),
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            session_id: "ses_glob".to_string(),
            directory: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            cancel: None,
            whole_read: false,
        }
    }

    #[tokio::test]
    async fn glob_truncation_sorts_before_applying_limit() {
        let dir = TempDir::new().unwrap();
        for name in ["z.rs", "m.rs", "a.rs", "b.rs"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let result = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*.rs", "limit": 2}))
            .await
            .expect("glob should succeed");
        let output = result.output.expect("text output");
        assert!(output.starts_with("a.rs\nb.rs"), "{output}");
        assert!(!output.contains("z.rs"), "{output}");
        assert_eq!(result.metadata.unwrap()["truncated"], true);
    }

    #[tokio::test]
    async fn glob_top_k_heap_tracks_exact_total_and_sorted_prefix() {
        let dir = TempDir::new().unwrap();
        for i in 0..150 {
            let sub = dir.path().join(format!("d{:02}", i % 10));
            fs::create_dir_all(&sub).unwrap();
            fs::write(sub.join(format!("f_{i:03}.rs")), "").unwrap();
        }
        let res = find_entries_parallel(&FindOptions {
            root: dir.path(),
            directory: dir.path(),
            pattern: "**/*.rs",
            exclude: None,
            hidden: true,
            no_ignore: true,
            include_dirs: false,
            max_depth: None,
            sort_by: GlobSortBy::Path,
            limit: 5,
            cancel: None,
        })
        .expect("find_entries_parallel succeeds");
        assert_eq!(res.total, 150);
        assert!(res.truncated);
        assert_eq!(
            res.entries,
            vec![
                "d00/f_000.rs",
                "d00/f_010.rs",
                "d00/f_020.rs",
                "d00/f_030.rs",
                "d00/f_040.rs",
            ]
        );

        let zero = find_entries_parallel(&FindOptions {
            root: dir.path(),
            directory: dir.path(),
            pattern: "**/*.rs",
            exclude: None,
            hidden: true,
            no_ignore: true,
            include_dirs: false,
            max_depth: None,
            sort_by: GlobSortBy::Path,
            limit: 0,
            cancel: None,
        })
        .expect("limit 0 succeeds");
        assert_eq!(zero.entries.len(), 0);
        assert_eq!(zero.total, 150);
        assert!(zero.truncated);

        let token = CancellationToken::new();
        token.cancel();
        let cancelled = find_entries_parallel(&FindOptions {
            root: dir.path(),
            directory: dir.path(),
            pattern: "**/*.rs",
            exclude: None,
            hidden: true,
            no_ignore: true,
            include_dirs: false,
            max_depth: None,
            sort_by: GlobSortBy::Path,
            limit: 5,
            cancel: Some(&token),
        })
        .unwrap_err();
        assert_eq!(cancelled, "Tool execution cancelled");
    }

    #[tokio::test]
    async fn glob_skips_protected_secret_files() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("clean.json"), "{}").unwrap();
        fs::write(dir.path().join("acp-profiles.json"), "{}").unwrap();
        fs::write(dir.path().join("antigravity-oauth-token.json"), "{}").unwrap();

        let result = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*.json"}))
            .await
            .expect("glob should succeed");
        let output = result.output.expect("text output");
        assert!(output.contains("clean.json"), "{output}");
        assert!(!output.contains("acp-profiles.json"), "{output}");
        assert!(!output.contains("antigravity-oauth-token.json"), "{output}");
    }

    #[tokio::test]
    async fn glob_supports_exclude_max_depth_dirs_mtime_and_total() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("nested");
        fs::create_dir(&sub).unwrap();
        fs::write(dir.path().join("top.rs"), "").unwrap();
        fs::write(dir.path().join("top.test.rs"), "").unwrap();
        fs::write(sub.join("deep.rs"), "").unwrap();

        let shallow = GlobTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "*",
                    "max_depth": 1,
                    "include_dirs": true,
                    "exclude": "*.test.rs"
                }),
            )
            .await
            .unwrap();
        let out = shallow.output.unwrap();
        assert!(out.contains("nested/"), "{out}");
        assert!(out.contains("top.rs"), "{out}");
        assert!(!out.contains("deep.rs"), "{out}");
        assert!(!out.contains("top.test.rs"), "{out}");

        let limited = GlobTool
            .execute(
                &ctx(dir.path()),
                json!({"pattern": "*.rs", "sort_by": "mtime", "limit": 1}),
            )
            .await
            .unwrap();
        let lim_meta = limited.metadata.unwrap();
        assert_eq!(lim_meta["count"], 1);
        assert_eq!(lim_meta["total"], 3);
        assert_eq!(lim_meta["truncated"], true);

        let err = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*", "path": "neste"}))
            .await
            .unwrap_err();
        assert!(err.message.contains("nested/"), "{}", err.message);
    }

    #[tokio::test]
    async fn glob_includes_gitignore_by_default_and_filters_when_no_ignore_is_false() {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::write(dir.path().join("node_modules/pkg/index.js"), "").unwrap();
        fs::write(dir.path().join("main.js"), "").unwrap();

        let default_res = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*.js"}))
            .await
            .expect("default glob succeeds");
        let default_out = default_res.output.unwrap();
        assert!(default_out.contains("main.js"), "{default_out}");
        assert!(
            default_out.contains("node_modules/pkg/index.js"),
            "{default_out}"
        );

        let filtered_res = GlobTool
            .execute(
                &ctx(dir.path()),
                json!({"pattern": "*.js", "no_ignore": false}),
            )
            .await
            .expect("filtered glob succeeds");
        let filtered_out = filtered_res.output.unwrap();
        assert!(filtered_out.contains("main.js"), "{filtered_out}");
        assert!(!filtered_out.contains("node_modules"), "{filtered_out}");
    }
}
