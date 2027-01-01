use std::collections::{BTreeSet, HashMap, VecDeque};
use std::ffi::OsString;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;

use super::super::files::tree_root_for;
use super::super::graph_ops::{
    extract_xml_attr, require_ripwire_binary, ripwire_failure_error, timeout_error_with_phase,
};
use super::super::precision::{PrecisionMode, scip_for_mode};
use super::super::ripwire::{
    RipwireFailure, compact_ripwire_cli_output, configured_ripwire_cold_timeout,
    configured_ripwire_timeout, run_ripwire_args_with_timeout_cancellable, trimmed_stderr,
};
use super::super::ripwire_mcp::{
    McpCallError, call_mcp_tool_with_timeouts, discover_asset_bundle_excludes,
};
use crate::{ToolContext, ToolError};

/// TTL for cached partitioned task bundles so parallel manual `subagent` calls
/// share the exact same graph partition without re-running `explore`.
const PARTITION_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_PARTITION_CACHE_ENTRIES: usize = 8;
const SHORT_PARTITION_TASK_CHARS: usize = 320;
const CONDENSED_PARTITION_TASK_MAX_CHARS: usize = 360;
const CONDENSED_SUMMARY_MAX_CHARS: usize = 160;

/// One disjoint worker slice produced by [`partition_task`].
#[derive(Debug, Clone)]
pub struct PartitionSlice {
    pub index: usize,
    pub files: Vec<String>,
    pub symbols: Vec<String>,
    pub text: String,
}

/// Complete partitioned task graph: shared interface core + N disjoint worker slices.
#[derive(Debug, Clone)]
pub struct PartitionedTask {
    pub shared_core: String,
    pub slices: Vec<PartitionSlice>,
    pub raw_text: String,
    pub engine: String,
}

impl PartitionedTask {
    /// Human+model formatted output when `code_map(operation="pack_task", partitions=N)` runs.
    #[must_use]
    pub fn format_for_tool(&self) -> String {
        if !self.raw_text.is_empty() && self.engine == "ripwire" {
            return self.raw_text.clone();
        }
        let mut out = format!(
            "<ctx-partitions engine=\"{}\" partitions=\"{}\">\n{}\n",
            self.engine,
            self.slices.len(),
            self.shared_core
        );
        for slice in &self.slices {
            let _ = writeln!(out, "{}", slice.text);
        }
        out.push_str("</ctx-partitions>");
        out
    }

    /// Format the prompt supplement injected into subagent worker `index`.
    #[must_use]
    pub fn prompt_section_for(&self, index: usize) -> Option<String> {
        if self.slices.is_empty() {
            return None;
        }
        let slice = &self.slices[index % self.slices.len()];
        let files_attr = if slice.files.is_empty() {
            "none".to_string()
        } else {
            slice.files.join(",")
        };
        let mut out = format!(
            "<partition index=\"{index}\" total=\"{}\" assigned_files=\"{files_attr}\">\n\
             Focus primarily on the modules/symbols assigned below; rely on <shared_core> for \
             cross-module contracts so sibling workers avoid redundant exploration.\n{}\n</partition>",
            self.slices.len(),
            slice.text
        );
        if !self.shared_core.trim().is_empty() {
            let _ = write!(out, "\n<shared_core>\n{}\n</shared_core>", self.shared_core);
        }
        Some(out)
    }

    /// Metadata summary attached to `code_map` or `subagent` results.
    #[must_use]
    pub fn metadata_summary(&self) -> Value {
        let partitions: Vec<Value> = self
            .slices
            .iter()
            .map(|s| {
                json!({
                    "index": s.index,
                    "files": s.files,
                    "symbols": s.symbols,
                })
            })
            .collect();
        json!({
            "engine": self.engine,
            "partition_count": self.slices.len(),
            "partitions": partitions,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct PartitionCacheKey {
    root: PathBuf,
    task: String,
    partitions: usize,
}

#[derive(Debug)]
struct CachedPartitionEntry {
    key: PartitionCacheKey,
    created: Instant,
    value: PartitionedTask,
}

enum FlightOutcome {
    Ready(Result<PartitionedTask, ToolError>),
    LeaderCancelled,
}

struct InFlightPartition {
    notify: Notify,
    outcome: StdMutex<Option<FlightOutcome>>,
}

impl InFlightPartition {
    fn new() -> Self {
        Self {
            notify: Notify::new(),
            outcome: StdMutex::new(None),
        }
    }

    fn finish(&self, outcome: FlightOutcome) {
        let mut guard = self
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        *guard = Some(outcome);
        drop(guard);
        self.notify.notify_waiters();
    }

    fn take_outcome(&self) -> Option<FlightOutcome> {
        let guard = self
            .outcome
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        match guard.as_ref()? {
            FlightOutcome::Ready(res) => Some(FlightOutcome::Ready(res.clone())),
            FlightOutcome::LeaderCancelled => Some(FlightOutcome::LeaderCancelled),
        }
    }
}

fn in_flight_partitions() -> &'static StdMutex<HashMap<PartitionCacheKey, Arc<InFlightPartition>>> {
    static IN_FLIGHT: OnceLock<StdMutex<HashMap<PartitionCacheKey, Arc<InFlightPartition>>>> =
        OnceLock::new();
    IN_FLIGHT.get_or_init(|| StdMutex::new(HashMap::new()))
}

struct InFlightLeaderGuard {
    key: PartitionCacheKey,
    slot: Arc<InFlightPartition>,
    disarmed: bool,
}

impl InFlightLeaderGuard {
    fn remove_entry(&self) {
        let mut map = in_flight_partitions()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if map
            .get(&self.key)
            .is_some_and(|existing| Arc::ptr_eq(existing, &self.slot))
        {
            map.remove(&self.key);
        }
    }

    fn complete(mut self, outcome: FlightOutcome) {
        self.remove_entry();
        self.slot.finish(outcome);
        self.disarmed = true;
    }
}

impl Drop for InFlightLeaderGuard {
    fn drop(&mut self) {
        if !self.disarmed {
            self.remove_entry();
            self.slot.finish(FlightOutcome::LeaderCancelled);
        }
    }
}

fn truncate_chars_on_word(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    let mut last_space = None;
    let mut cut_byte = text.len();
    for (count, (byte_idx, ch)) in text.char_indices().enumerate() {
        if count == max_chars {
            cut_byte = byte_idx;
            break;
        }
        if ch.is_whitespace() {
            last_space = Some(byte_idx);
        }
    }
    let chosen = last_space
        .filter(|idx| *idx >= cut_byte / 2)
        .unwrap_or(cut_byte);
    text[..chosen].trim_end().to_string()
}

fn is_high_signal_token(tok: &str) -> bool {
    let len = tok.len();
    if !(3..=80).contains(&len) || tok.starts_with("http://") || tok.starts_with("https://") {
        return false;
    }
    if tok.contains('/') {
        let has_code_ext = [
            ".rs", ".ts", ".tsx", ".js", ".jsx", ".py", ".go", ".c", ".cc", ".cpp", ".h", ".hpp",
            ".md", ".toml", ".json", ".jsonc", ".sql", ".sh",
        ]
        .iter()
        .any(|ext| tok.ends_with(ext));
        let has_known_prefix = [
            "crates/",
            "packages/",
            "src/",
            "ui/",
            "web/",
            "apps/",
            "tests/",
            "docs/",
        ]
        .iter()
        .any(|prefix| tok.starts_with(prefix));
        return has_code_ext || has_known_prefix;
    }
    if tok.contains("::") {
        return tok.split("::").all(|seg| {
            !seg.is_empty() && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        });
    }
    let all_ident = tok.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    if all_ident && tok.chars().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        // snake_case identifier
        if tok.contains('_') && len >= 4 && tok.chars().any(|c| c.is_ascii_lowercase()) {
            return true;
        }
        // PascalCase / camelCase identifier (uppercase after first character avoids prose words)
        if len >= 4
            && tok.chars().any(|c| c.is_ascii_lowercase())
            && tok.chars().skip(1).any(|c| c.is_ascii_uppercase())
        {
            return true;
        }
    }
    false
}

/// Condense verbose multi-paragraph prompts into a crisp, high-signal query for
/// `ripwire explore(partition=N)`.
///
/// Short tasks (`<= 320` chars) are preserved trimmed verbatim. Long prompts
/// retain their opening concise summary lines plus unique backticked paths,
/// crate names, and Rust/TS symbol identifiers within ~360 characters.
#[must_use]
pub fn condense_partition_task(task: &str) -> String {
    let trimmed = task.trim();
    if trimmed.chars().count() <= SHORT_PARTITION_TASK_CHARS {
        return trimmed.to_string();
    }

    let mut summary = String::new();
    for raw_line in trimmed.lines() {
        let line = raw_line
            .trim()
            .trim_start_matches('#')
            .trim_start_matches(['-', '*', '>'])
            .trim();
        if line.is_empty() {
            if !summary.is_empty() {
                break;
            }
            continue;
        }
        let collapsed: String = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if collapsed.is_empty() {
            continue;
        }
        if !summary.is_empty() {
            let next_len = summary.chars().count() + 1 + collapsed.chars().count();
            if next_len > CONDENSED_SUMMARY_MAX_CHARS {
                break;
            }
            summary.push(' ');
            summary.push_str(&collapsed);
        } else if collapsed.chars().count() <= CONDENSED_SUMMARY_MAX_CHARS {
            summary.push_str(&collapsed);
        } else {
            summary.push_str(&truncate_chars_on_word(
                &collapsed,
                CONDENSED_SUMMARY_MAX_CHARS,
            ));
            break;
        }
    }

    let mut signals: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut push_signal = |raw: &str| {
        let candidate = raw.trim().trim_matches(|c: char| {
            matches!(
                c,
                ',' | ';' | ':' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '.'
            )
        });
        let len = candidate.chars().count();
        if !(2..=80).contains(&len) || candidate.contains('\n') || candidate.contains('\r') {
            return;
        }
        if summary.contains(candidate) {
            return;
        }
        if seen.insert(candidate.to_string()) {
            signals.push(candidate.to_string());
        }
    };

    // Pass 1: inline backticked spans (file paths, crates, symbols, flags).
    let mut rest = trimmed;
    while let Some(open) = rest.find('`') {
        let after_open = &rest[open + 1..];
        if after_open.starts_with("``") {
            let skip = after_open.find('\n').map_or(after_open.len(), |i| i + 1);
            rest = &after_open[skip..];
            continue;
        }
        let Some(close) = after_open.find('`') else {
            break;
        };
        let span = &after_open[..close];
        if !span.contains('\n') && span.split_whitespace().count() <= 4 {
            push_signal(span);
        }
        rest = &after_open[close + 1..];
    }

    // Pass 2: unbackticked file paths and Rust/TS symbol identifiers.
    for word in trimmed.split_whitespace() {
        let cleaned = word
            .trim_matches(|c: char| {
                matches!(
                    c,
                    '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}' | '"' | '\'' | '<' | '>'
                )
            })
            .trim_end_matches(['.', ':']);
        if is_high_signal_token(cleaned) {
            push_signal(cleaned);
        }
    }

    let mut out = summary;
    let mut current_chars = out.chars().count();
    for sig in signals {
        let sig_chars = sig.chars().count();
        let needed = sig_chars + usize::from(!out.is_empty());
        if current_chars + needed > CONDENSED_PARTITION_TASK_MAX_CHARS {
            continue;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&sig);
        current_chars += needed;
    }

    if out.is_empty() {
        truncate_chars_on_word(trimmed, CONDENSED_PARTITION_TASK_MAX_CHARS)
    } else {
        out
    }
}

fn partition_cache() -> &'static StdMutex<VecDeque<CachedPartitionEntry>> {
    static CACHE: OnceLock<StdMutex<VecDeque<CachedPartitionEntry>>> = OnceLock::new();
    CACHE.get_or_init(|| StdMutex::new(VecDeque::new()))
}

fn get_cached_partition(key: &PartitionCacheKey) -> Option<PartitionedTask> {
    let now = Instant::now();
    let mut guard = partition_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|e| now.duration_since(e.created) < PARTITION_CACHE_TTL);
    guard
        .iter()
        .find(|e| &e.key == key)
        .map(|e| e.value.clone())
}

fn put_cached_partition(key: PartitionCacheKey, value: PartitionedTask) {
    let now = Instant::now();
    let mut guard = partition_cache()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retain(|e| now.duration_since(e.created) < PARTITION_CACHE_TTL && e.key != key);
    while guard.len() >= MAX_PARTITION_CACHE_ENTRIES {
        guard.pop_front();
    }
    guard.push_back(CachedPartitionEntry {
        key,
        created: now,
        value,
    });
}

/// Partition `task` into `partitions` disjoint graph slices + shared core via
/// `ripwire --mcp` (`explore` with `partition: N`), auto-installing `ripwire`
/// when enabled and returning an honest error if unavailable or unparseable.
pub async fn partition_task(
    ctx: &ToolContext,
    target_path: &Path,
    task: &str,
    partitions: usize,
    budget_tokens: usize,
) -> Result<PartitionedTask, ToolError> {
    partition_task_with_precision(
        ctx,
        target_path,
        task,
        partitions,
        budget_tokens,
        PrecisionMode::Hybrid,
    )
    .await
}
