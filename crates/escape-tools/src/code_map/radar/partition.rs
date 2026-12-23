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

/// Variant of [`partition_task`] honoring an explicit [`PrecisionMode`].
pub async fn partition_task_with_precision(
    ctx: &ToolContext,
    target_path: &Path,
    task: &str,
    partitions: usize,
    budget_tokens: usize,
    precision: PrecisionMode,
) -> Result<PartitionedTask, ToolError> {
    let binary = require_ripwire_binary(ctx, "pack_task").await?;
    partition_task_with_binary(
        &binary,
        ctx,
        target_path,
        task,
        partitions,
        budget_tokens,
        precision,
    )
    .await
}

async fn partition_task_with_binary(
    binary: &Path,
    ctx: &ToolContext,
    target_path: &Path,
    task: &str,
    partitions: usize,
    budget_tokens: usize,
    precision: PrecisionMode,
) -> Result<PartitionedTask, ToolError> {
    let count = partitions.clamp(2, 16);
    let root = tree_root_for(ctx, target_path);
    let canonical = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let condensed = condense_partition_task(task);
    let key = PartitionCacheKey {
        root: canonical,
        task: condensed.clone(),
        partitions: count,
    };
    let cancel = ctx.cancel.clone().unwrap_or_default();

    loop {
        if cancel.is_cancelled() {
            return Err(ToolError::new("Tool execution cancelled"));
        }
        if let Some(cached) = get_cached_partition(&key) {
            return Ok(cached);
        }

        let maybe_follower = {
            let mut map = in_flight_partitions()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = map.get(&key) {
                Ok(Arc::clone(existing))
            } else {
                let slot = Arc::new(InFlightPartition::new());
                map.insert(key.clone(), Arc::clone(&slot));
                Err(slot)
            }
        };

        match maybe_follower {
            Ok(slot) => {
                // Register waiter BEFORE checking outcome so no notification can be missed.
                let notified = slot.notify.notified();
                if let Some(outcome) = slot.take_outcome() {
                    match outcome {
                        FlightOutcome::Ready(res) => return res,
                        FlightOutcome::LeaderCancelled => continue,
                    }
                }
                tokio::select! {
                    () = cancel.cancelled() => {
                        return Err(ToolError::new("Tool execution cancelled"));
                    }
                    () = notified => {}
                }
                if let Some(FlightOutcome::Ready(res)) = slot.take_outcome() {
                    return res;
                }
            }
            Err(slot) => {
                let guard = InFlightLeaderGuard {
                    key: key.clone(),
                    slot,
                    disarmed: false,
                };
                let result = execute_partition_rpc(
                    binary,
                    &root,
                    &condensed,
                    count,
                    budget_tokens.max(300),
                    precision,
                    &cancel,
                )
                .await;
                match result {
                    Ok(parsed) => {
                        put_cached_partition(key, parsed.clone());
                        guard.complete(FlightOutcome::Ready(Ok(parsed.clone())));
                        return Ok(parsed);
                    }
                    Err(err) if cancel.is_cancelled() => {
                        guard.complete(FlightOutcome::LeaderCancelled);
                        return Err(err);
                    }
                    Err(err) => {
                        guard.complete(FlightOutcome::Ready(Err(err.clone())));
                        return Err(err);
                    }
                }
            }
        }
    }
}

async fn execute_partition_rpc(
    binary: &Path,
    root: &Path,
    condensed_task: &str,
    count: usize,
    budget: usize,
    precision: PrecisionMode,
    cancel: &CancellationToken,
) -> Result<PartitionedTask, ToolError> {
    let scip = scip_for_mode(root, precision);
    let warm_timeout = configured_ripwire_timeout();
    let cold_timeout = configured_ripwire_cold_timeout();

    match call_mcp_tool_with_timeouts(
        binary,
        root,
        scip.as_deref(),
        cancel,
        warm_timeout,
        cold_timeout,
        "explore",
        &json!({
            "path": root,
            "task": condensed_task,
            "partition": count,
            "budget_tokens": budget,
        }),
    )
    .await
    {
        Ok(out) => {
            let cleaned = compact_ripwire_cli_output(&out.text);
            parse_ripwire_partitions(&cleaned, count).ok_or_else(|| {
                ripwire_failure_error(
                    "pack_task",
                    Some("ripwire explore did not return partition bundles".to_owned()),
                    trimmed_stderr(&out.stderr),
                )
            })
        }
        Err(McpCallError::Timeout { timeout, cold }) => {
            Err(timeout_error_with_phase("pack_task", timeout, cold))
        }
        Err(McpCallError::Cancelled) => Err(ToolError::new("Tool execution cancelled")),
        Err(McpCallError::CliOnly { stderr } | McpCallError::Io { stderr, .. }) => {
            execute_partition_cli_fallback(
                binary,
                root,
                scip.as_deref(),
                condensed_task,
                count,
                budget,
                cold_timeout,
                cancel,
                &stderr,
            )
            .await
        }
        Err(McpCallError::Tool { message, stderr }) => Err(ripwire_failure_error(
            "pack_task",
            Some(format!("ripwire explore failed: {message}")),
            trimmed_stderr(&stderr),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
async fn execute_partition_cli_fallback(
    binary: &Path,
    root: &Path,
    scip_path: Option<&Path>,
    condensed_task: &str,
    count: usize,
    budget: usize,
    timeout: Duration,
    cancel: &CancellationToken,
    mcp_stderr: &[u8],
) -> Result<PartitionedTask, ToolError> {
    let mut args = vec![OsString::from(root.as_os_str())];
    for exclude in discover_asset_bundle_excludes(root) {
        args.push(OsString::from(format!("--exclude={exclude}")));
    }
    if let Some(scip) = scip_path {
        args.push(OsString::from(format!("--scip={}", scip.display())));
    }
    args.push(OsString::from(format!("--pack-task={condensed_task}")));
    args.push(OsString::from(format!("--partition={count}")));
    args.push(OsString::from(format!("--token-budget={budget}")));

    match run_ripwire_args_with_timeout_cancellable(binary, &args, &[], timeout, Some(cancel)).await
    {
        Ok(run) => {
            let cleaned = compact_ripwire_cli_output(&run.stdout);
            parse_ripwire_partitions(&cleaned, count).ok_or_else(|| {
                ripwire_failure_error(
                    "pack_task",
                    Some(
                        "ripwire --pack-task --partition did not return partition bundles"
                            .to_owned(),
                    ),
                    trimmed_stderr(&run.stderr).or_else(|| trimmed_stderr(mcp_stderr)),
                )
            })
        }
        Err(RipwireFailure::Timeout { timeout }) => {
            Err(timeout_error_with_phase("pack_task", timeout, true))
        }
        Err(RipwireFailure::Spawn { message }) => {
            if cancel.is_cancelled() {
                Err(ToolError::new("Tool execution cancelled"))
            } else {
                Err(ripwire_failure_error(
                    "pack_task",
                    Some(message),
                    trimmed_stderr(mcp_stderr),
                ))
            }
        }
        Err(RipwireFailure::Exit { code, stderr }) => Err(ripwire_failure_error(
            "pack_task",
            Some(format!(
                "ripwire --pack-task --partition exited with status {}",
                code.map_or_else(|| "signal".to_owned(), |c| c.to_string())
            )),
            trimmed_stderr(&stderr).or_else(|| trimmed_stderr(mcp_stderr)),
        )),
    }
}

fn parse_ripwire_partitions(xml: &str, requested: usize) -> Option<PartitionedTask> {
    let mut shared_core = String::new();
    let mut slices = Vec::new();
    let mut cursor = 0usize;

    while let Some(rel_start) = xml[cursor..].find("<bundle ") {
        let start = cursor + rel_start;
        let Some(rel_tag_end) = xml[start..].find('>') else {
            break;
        };
        let open_tag = &xml[start..=(start + rel_tag_end)];
        let after_open = start + rel_tag_end + 1;
        let Some(rel_close) = xml[after_open..].find("</bundle>") else {
            break;
        };
        let inner = &xml[after_open..after_open + rel_close];
        cursor = after_open + rel_close + "</bundle>".len();

        let role = extract_xml_attr(open_tag, "role").unwrap_or("");
        if role == "core" {
            shared_core = inner.trim().to_string();
        } else if role == "partition" {
            let idx = extract_xml_attr(open_tag, "i")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(slices.len());
            let (files, symbols) = extract_bundle_files_and_symbols(inner);
            slices.push(PartitionSlice {
                index: idx,
                files,
                symbols,
                text: inner.trim().to_string(),
            });
        }
    }

    if slices.is_empty() {
        // On small repositories `ripwire 0.6.8` emits a valid `<ctx-partitions`
        // envelope with `partitions="0"` and places every discovered symbol in
        // `<bundle role="core">`. Split those ripwire-returned entries cleanly
        // so parallel callers still receive disjoint slices without a native
        // fallback index.
        if xml.contains("<ctx-partitions") && !shared_core.is_empty() {
            slices = split_core_bundle(&shared_core, requested);
        } else {
            return None;
        }
    }
    slices.sort_by_key(|s| s.index);
    if slices.len() > requested {
        slices.truncate(requested);
    }
    Some(PartitionedTask {
        shared_core,
        slices,
        raw_text: xml.to_string(),
        engine: "ripwire".to_string(),
    })
}

fn split_core_bundle(shared_core: &str, requested: usize) -> Vec<PartitionSlice> {
    let (files, symbols) = extract_bundle_files_and_symbols(shared_core);
    let count = requested.max(1);
    let mut bucket_files: Vec<Vec<String>> = vec![Vec::new(); count];
    let mut bucket_symbols: Vec<Vec<String>> = vec![Vec::new(); count];
    for (i, file) in files.iter().enumerate() {
        bucket_files[i % count].push(file.clone());
    }
    for (i, sym) in symbols.iter().enumerate() {
        bucket_symbols[i % count].push(sym.clone());
    }
    let core_snippet = shared_core.trim();
    (0..count)
        .map(|index| {
            let assigned_files = std::mem::take(&mut bucket_files[index]);
            let assigned_symbols = std::mem::take(&mut bucket_symbols[index]);
            let text = if assigned_files.is_empty() && assigned_symbols.is_empty() {
                core_snippet.to_string()
            } else {
                format!(
                    "files: {}\nsymbols: {}",
                    if assigned_files.is_empty() {
                        "(shared)".to_string()
                    } else {
                        assigned_files.join(", ")
                    },
                    if assigned_symbols.is_empty() {
                        "(none)".to_string()
                    } else {
                        assigned_symbols.join(", ")
                    }
                )
            };
            PartitionSlice {
                index,
                files: assigned_files,
                symbols: assigned_symbols,
                text,
            }
        })
        .collect()
}

fn extract_bundle_files_and_symbols(inner: &str) -> (Vec<String>, Vec<String>) {
    let mut files = BTreeSet::new();
    let mut symbols = Vec::new();
    let mut seen_syms = BTreeSet::new();
    for tag_name in ["<d ", "<f ", "<c "] {
        let mut rest = inner;
        while let Some(pos) = rest.find(tag_name) {
            rest = &rest[pos..];
            let Some(end) = rest.find('>') else {
                break;
            };
            let tag = &rest[..=end];
            rest = &rest[end + 1..];
            if let Some(p) = extract_xml_attr(tag, "p") {
                let file = p.rsplit_once(':').map_or(p, |(f, _)| f);
                if !file.is_empty() {
                    files.insert(file.to_string());
                }
            }
            if let Some(n) = extract_xml_attr(tag, "n")
                && seen_syms.insert(n.to_string())
            {
                symbols.push(n.to_string());
            }
        }
    }
    (files.into_iter().collect(), symbols)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt as _;

    #[test]
    fn parse_ripwire_partitions_splits_core_only_envelope() {
        let xml = r#"<ctx-partitions schema="ripwire.pack-task/v1" partitions="0" requested="2"><bundle role="core" symbols="2"><ctx task="a b"><sigs><d l="1" n="alpha" p="a.rs">pub fn alpha()</d><d l="1" n="beta" p="b.rs">pub fn beta()</d></sigs></ctx></bundle></ctx-partitions>"#;
        let parsed = parse_ripwire_partitions(xml, 2).expect("core-only partitions parse");
        assert_eq!(parsed.engine, "ripwire");
        assert_eq!(parsed.slices.len(), 2);
        assert_eq!(parsed.slices[0].files, vec!["a.rs"]);
        assert_eq!(parsed.slices[1].files, vec!["b.rs"]);
        assert!(parse_ripwire_partitions("not xml at all", 2).is_none());
    }

    #[test]
    fn condense_partition_task_preserves_short_and_compacts_long_prompts() {
        let short = "  Investigate `partition_task` timeout in `escape-tools`  ";
        assert_eq!(condense_partition_task(short), short.trim());

        let long = format!(
            "# Goal 1: Fix ripwire timeout and partition failures\n\n\
             Inspect `crates/escape-tools/src/code_map/ripwire_mcp/client.rs` and \
             `crates/escape-tools/src/code_map/radar/partition.rs` where `call_mcp_tool_with_scip` \
             and McpDaemon::spawn_and_init suffer from cold-start timeouts under load.\n\n\
             Additional prose explaining background context across many paragraphs: {}\n\
             Also check KeyHealthTool and `crates/fud-webapp/static/assets` exclusions.",
            "repeated explanation words ".repeat(40)
        );
        assert!(long.chars().count() > 1_000);
        let condensed = condense_partition_task(&long);
        assert!(
            condensed.chars().count() <= CONDENSED_PARTITION_TASK_MAX_CHARS,
            "condensed task exceeded budget ({}): {condensed}",
            condensed.chars().count()
        );
        assert!(
            condensed.contains("Fix ripwire timeout"),
            "missing summary prefix: {condensed}"
        );
        assert!(
            condensed.contains("crates/escape-tools/src/code_map/ripwire_mcp/client.rs"),
            "missing backticked path: {condensed}"
        );
        assert!(
            condensed.contains("call_mcp_tool_with_scip"),
            "missing symbol identifier: {condensed}"
        );

        // Multi-byte UTF-8 prompt never panics on char boundaries.
        let unicode_long = format!("Éxplore résumé {}", "日本語テスト ".repeat(80));
        let unicode_condensed = condense_partition_task(&unicode_long);
        assert!(unicode_condensed.chars().count() <= CONDENSED_PARTITION_TASK_MAX_CHARS);
    }

    #[cfg(unix)]
    fn write_exec_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn single_flight_dedups_concurrent_partition_task_calls() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("repo");
        fs::create_dir_all(&root).unwrap();
        let calls_log = dir.path().join("explore_calls.log");
        let script = write_exec_script(
            dir.path(),
            "fake-ripwire-sf",
            &format!(
                r#"#!/usr/bin/env python3
import json, sys, time

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    method = msg.get("method")
    rid = msg.get("id")
    if method == "initialize":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"protocolVersion":"2024-11-05","capabilities":{{}}}}}}), flush=True)
    elif method == "resources/read":
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"contents":[{{"uri":"ripwire://legend-dict/full","text":"dict"}}]}}}}), flush=True)
    elif method == "tools/call":
        time.sleep(0.15)
        with open({calls_log:?}, "a") as f:
            f.write(msg["params"]["name"] + "\n")
        txt = '<ctx-partitions><bundle role="core"><d l="1" n="Core" p="core.rs:1"/></bundle><bundle role="partition" i="0"><d l="1" n="A" p="a.rs:1"/></bundle><bundle role="partition" i="1"><d l="1" n="B" p="b.rs:1"/></bundle></ctx-partitions>'
        print(json.dumps({{"jsonrpc":"2.0","id":rid,"result":{{"content":[{{"type":"text","text":txt}}],"isError":False}}}}), flush=True)
"#,
                calls_log = calls_log.to_string_lossy().into_owned(),
            ),
        );

        let ctx = ToolContext {
            session_id: "ses_sf".to_owned(),
            directory: root.clone(),
            cwd: root.clone(),
            cancel: None,
            whole_read: false,
        };
        let task = format!("single-flight-task-{}", crate::util::unique());
        let mut handles = Vec::new();
        for _ in 0..4 {
            let script = script.clone();
            let ctx = ctx.clone();
            let root = root.clone();
            let task = task.clone();
            handles.push(tokio::spawn(async move {
                partition_task_with_binary(
                    &script,
                    &ctx,
                    &root,
                    &task,
                    2,
                    1200,
                    PrecisionMode::Fast,
                )
                .await
            }));
        }
        let mut results = Vec::new();
        for handle in handles {
            results.push(handle.await.unwrap().expect("partition succeeds"));
        }
        assert_eq!(results.len(), 4);
        for res in &results {
            assert_eq!(res.slices.len(), 2);
            assert_eq!(res.slices[0].files, vec!["a.rs"]);
            assert_eq!(res.slices[1].files, vec!["b.rs"]);
        }
        let call_lines = fs::read_to_string(&calls_log).unwrap();
        assert_eq!(
            call_lines.lines().count(),
            1,
            "4 concurrent identical partition calls must coalesce to 1 RPC: {call_lines}"
        );
        let canonical = fs::canonicalize(&root).unwrap_or(root);
        let key = PartitionCacheKey {
            root: canonical,
            task,
            partitions: 2,
        };
        assert!(
            !in_flight_partitions()
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(&key),
            "in-flight entry must be cleaned up after completion"
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn partition_falls_back_to_cli_when_binary_is_cli_only() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("repo_cli");
        fs::create_dir_all(root.join("static/assets")).unwrap();
        fs::write(root.join("static/assets/bundle.min.js"), "console.log(1);").unwrap();
        let argv_log = dir.path().join("cli_argv.log");
        let script = write_exec_script(
            dir.path(),
            "cli-only-partition",
            &format!(
                r#"#!/bin/sh
for arg in "$@"; do
  if [ "$arg" = "--mcp" ]; then
    echo "not json rpc"
    exit 0
  fi
done
printf '%s\n' "$@" > {argv_log:?}
printf '<ctx-partitions><bundle role="core"><d l="1" n="Core" p="lib.rs:1"/></bundle><bundle role="partition" i="0"><d l="1" n="Alpha" p="a.rs:1"/></bundle><bundle role="partition" i="1"><d l="1" n="Beta" p="b.rs:1"/></bundle></ctx-partitions>\n'
"#,
                argv_log = argv_log.to_string_lossy().into_owned(),
            ),
        );

        let ctx = ToolContext {
            session_id: "ses_cli_fb".to_owned(),
            directory: root.clone(),
            cwd: root.clone(),
            cancel: None,
            whole_read: false,
        };
        let task = format!("cli-fallback-task-{}", crate::util::unique());
        let parsed =
            partition_task_with_binary(&script, &ctx, &root, &task, 2, 1500, PrecisionMode::Fast)
                .await
                .expect("CLI fallback succeeds");
        assert_eq!(parsed.slices.len(), 2);
        let argv = fs::read_to_string(&argv_log).unwrap();
        assert!(argv.contains(&format!("--pack-task={task}")), "{argv}");
        assert!(argv.contains("--partition=2"), "{argv}");
        assert!(argv.contains("--token-budget=1500"), "{argv}");
        assert!(argv.contains("--exclude=static/assets/"), "{argv}");
    }
}
