//! `GET /api/fs/find?query=&type=&limit=` recursive search.

use std::cmp::Ordering;
use std::collections::BinaryHeap;
use std::path::Path;
use std::sync::{Arc, Mutex};

use axum::Json;
use axum::extract::rejection::QueryRejection;
use axum::extract::{Query, State};
use axum::http::HeaderMap;
use escape_types::{ApiError, LocationEnvelope};
use ignore::{WalkBuilder, WalkState};
use serde::Deserialize;

use crate::AppState;
use crate::data::location;
use crate::data::query_error;
use crate::error::ErrorResponse;

use super::entries::{entry_for, is_listable, relative};
use super::errors::internal;
use super::paths::canonical_root;
use super::types::FsEntry;

const DEFAULT_FIND_LIMIT: usize = 100;
const MAX_FIND_LIMIT: usize = 1000;

/// `GET /api/fs/find?query=&type=&limit=`
pub async fn find(
    State(state): State<AppState>,
    headers: HeaderMap,
    params: Result<Query<FindQuery>, QueryRejection>,
) -> Result<Json<LocationEnvelope<Vec<FsEntry>>>, ErrorResponse> {
    let Query(params) = params.map_err(|error| ErrorResponse::from(query_error(error)))?;
    let resolved = location::resolve(&state, &headers, None, params.directory.as_deref());
    let root = canonical_root(&resolved)?;
    let kind = parse_find_type(params.kind.as_deref())?;
    let limit = match params.limit.as_deref() {
        None | Some("") => DEFAULT_FIND_LIMIT,
        Some(raw) => raw.trim().parse::<usize>().map_err(|_| {
            ErrorResponse::from(ApiError::new(
                400,
                "SchemaError",
                format!("Invalid find limit: {raw}"),
            ))
        })?,
    }
    .min(MAX_FIND_LIMIT);

    let query = params.query;
    let include_gitignored = params
        .no_ignore
        .unwrap_or_else(escape_tools::search_defaults::include_gitignored);
    let include_hidden = params
        .hidden
        .unwrap_or_else(escape_tools::search_defaults::include_hidden);
    let entries = tokio::task::spawn_blocking(move || {
        walk(
            &root,
            &query,
            kind,
            limit,
            include_gitignored,
            include_hidden,
        )
    })
    .await
    .map_err(|error| ErrorResponse::from(internal(error)))?;

    Ok(Json(LocationEnvelope::new(resolved.reference(), entries)))
}

/// `GET /api/fs/find` query.
#[derive(Debug, Deserialize)]
pub struct FindQuery {
    query: String,
    #[serde(rename = "type")]
    kind: Option<String>,
    limit: Option<String>,
    no_ignore: Option<bool>,
    hidden: Option<bool>,
    #[serde(rename = "location[directory]")]
    directory: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FindType {
    All,
    File,
    Directory,
}

fn parse_find_type(value: Option<&str>) -> Result<FindType, ErrorResponse> {
    match value.unwrap_or("all") {
        "all" | "" => Ok(FindType::All),
        "file" => Ok(FindType::File),
        "directory" => Ok(FindType::Directory),
        other => Err(ErrorResponse::from(ApiError::new(
            400,
            "SchemaError",
            format!("Unknown find type {other:?}; expected all, file or directory"),
        ))),
    }
}

enum QueryMatcher {
    Empty,
    AsciiLower(Vec<u8>),
    UnicodeLower(String),
}

impl QueryMatcher {
    fn new(query: &str) -> Self {
        if query.is_empty() {
            Self::Empty
        } else if query.is_ascii() {
            Self::AsciiLower(query.to_ascii_lowercase().into_bytes())
        } else {
            Self::UnicodeLower(query.to_lowercase())
        }
    }

    fn matches(&self, haystack: &str) -> bool {
        match self {
            Self::Empty => true,
            Self::AsciiLower(needle) => haystack
                .as_bytes()
                .windows(needle.len())
                .any(|window| window.eq_ignore_ascii_case(needle)),
            Self::UnicodeLower(needle) => haystack.to_lowercase().contains(needle),
        }
    }
}

struct HeapEntry(FsEntry);

impl PartialEq for HeapEntry {
    fn eq(&self, other: &Self) -> bool {
        self.0.path == other.0.path
    }
}

impl Eq for HeapEntry {}

impl PartialOrd for HeapEntry {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for HeapEntry {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.path.cmp(&other.0.path)
    }
}

fn push_top_k(heap: &mut BinaryHeap<HeapEntry>, entry: FsEntry, limit: usize) {
    if heap.len() < limit {
        heap.push(HeapEntry(entry));
    } else if heap
        .peek()
        .is_some_and(|worst| entry.path.as_str() < worst.0.path.as_str())
    {
        heap.pop();
        heap.push(HeapEntry(entry));
    }
}

struct ThreadHeap {
    local: BinaryHeap<HeapEntry>,
    shared: Arc<Mutex<BinaryHeap<HeapEntry>>>,
    limit: usize,
}

impl Drop for ThreadHeap {
    fn drop(&mut self) {
        if self.local.is_empty() {
            return;
        }
        let mut shared = self
            .shared
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for item in self.local.drain() {
            push_top_k(&mut shared, item.0, self.limit);
        }
    }
}

fn walk(
    root: &Path,
    query: &str,
    kind: FindType,
    limit: usize,
    include_gitignored: bool,
    include_hidden: bool,
) -> Vec<FsEntry> {
    if limit == 0 {
        return Vec::new();
    }
    let matcher = Arc::new(QueryMatcher::new(query));
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get().clamp(1, 8));
    let shared: Arc<Mutex<BinaryHeap<HeapEntry>>> = Arc::new(Mutex::new(BinaryHeap::new()));
    let mut builder = WalkBuilder::new(root);
    builder
        .threads(threads)
        .standard_filters(!include_gitignored)
        .require_git(false)
        .hidden(!include_hidden)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"));
    builder.build_parallel().run(|| {
        let matcher = Arc::clone(&matcher);
        let mut thread_heap = ThreadHeap {
            local: BinaryHeap::new(),
            shared: Arc::clone(&shared),
            limit,
        };
        Box::new(move |result| {
            let Ok(entry) = result else {
                return WalkState::Continue;
            };
            if entry.depth() == 0 {
                return WalkState::Continue;
            }
            let file_type = entry.file_type();
            let selected = match kind {
                FindType::File => file_type.is_some_and(|value| value.is_file()),
                FindType::Directory => file_type.is_some_and(|value| value.is_dir()),
                FindType::All => true,
            };
            if !selected {
                return WalkState::Continue;
            }
            let path = entry.path();
            let rel_path = relative(root, path);
            if !matcher.matches(&rel_path) {
                return WalkState::Continue;
            }
            if thread_heap.local.len() >= limit
                && thread_heap
                    .local
                    .peek()
                    .is_some_and(|worst| rel_path.as_str() >= worst.0.path.as_str())
            {
                return WalkState::Continue;
            }
            if escape_tools::sandbox::is_protected_secret_path(path) {
                return WalkState::Continue;
            }
            let Ok(meta) = entry.metadata() else {
                return WalkState::Continue;
            };
            if !is_listable(&meta) {
                return WalkState::Continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(fs_entry) = entry_for(root, name, path, &meta) {
                push_top_k(&mut thread_heap.local, fs_entry, limit);
            }
            WalkState::Continue
        })
    });
    let heap = shared
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .drain()
        .collect::<BinaryHeap<_>>();
    heap.into_sorted_vec().into_iter().map(|e| e.0).collect()
}
