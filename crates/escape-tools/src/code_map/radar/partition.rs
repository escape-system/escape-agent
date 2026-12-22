use std::collections::{BTreeSet, VecDeque};
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex as StdMutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use super::super::files::tree_root_for;
use super::super::graph_ops::{extract_xml_attr, require_ripwire_binary, ripwire_failure_error};
use super::super::precision::{PrecisionMode, scip_for_mode};
use super::super::ripwire::{compact_ripwire_cli_output, trimmed_stderr};
use super::super::ripwire_mcp::call_mcp_tool_with_scip;
use crate::{ToolContext, ToolError};

/// TTL for cached partitioned task bundles so parallel manual `subagent` calls
/// share the exact same graph partition without re-running `explore`.
const PARTITION_CACHE_TTL: Duration = Duration::from_secs(60);
const MAX_PARTITION_CACHE_ENTRIES: usize = 8;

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

#[derive(Debug, Clone, PartialEq, Eq)]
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
    let count = partitions.clamp(2, 16);
    let root = tree_root_for(ctx, target_path);
    let canonical = fs::canonicalize(&root).unwrap_or_else(|_| root.clone());
    let key = PartitionCacheKey {
        root: canonical,
        task: task.trim().to_string(),
        partitions: count,
    };
    if let Some(cached) = get_cached_partition(&key) {
        return Ok(cached);
    }

    let binary = require_ripwire_binary(ctx, "pack_task").await?;
    let cancel = ctx.cancel.clone().unwrap_or_default();
    let scip = scip_for_mode(&root, precision);
    let timeout = super::super::ripwire::configured_ripwire_timeout();
    let out = call_mcp_tool_with_scip(
        &binary,
        &root,
        scip.as_deref(),
        &cancel,
        timeout,
        "explore",
        &json!({
            "path": root,
            "task": task,
            "partition": count,
            "budget_tokens": budget_tokens.max(300),
        }),
    )
    .await
    .map_err(|err| {
        ripwire_failure_error(
            "pack_task",
            Some(format!("ripwire explore failed: {err:?}")),
            None,
        )
    })?;
    let cleaned = compact_ripwire_cli_output(&out.text);
    let Some(parsed) = parse_ripwire_partitions(&cleaned, count) else {
        return Err(ripwire_failure_error(
            "pack_task",
            Some("ripwire explore did not return partition bundles".to_owned()),
            trimmed_stderr(&out.stderr),
        ));
    };
    put_cached_partition(key, parsed.clone());
    Ok(parsed)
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
}
