//! Patch assembly and per-file rows for `/api/vcs/diff` and `/api/vcs/diff/file`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use escape_types::ApiError;
use futures_util::stream::{self, StreamExt};
use serde_json::{Value, json};
use tokio::io::AsyncReadExt;

use super::git::{default_branch, git_failure, has_head, merge_base, run_git};
use super::status::{Change, diff_names, numstat, status_changes};
use super::{MAX_DIFF_BYTES, MAX_FILE_PATCH_BYTES, MAX_STAT_BYTES};

fn patch_args<'a>(unified: &'a str, reference: &'a str, target: Option<&'a str>) -> Vec<&'a str> {
    let mut args = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--patch",
        "--no-ext-diff",
        "--no-renames",
        unified,
        reference,
    ];
    if let Some(target) = target {
        args.push(target);
    }
    args.extend(["--", "."]);
    args
}

/// One patch for every tracked change, split by file header.
///
/// When stdout hits `limit`, keeps all complete preceding file patches and
/// drops only the trailing partial chunk (matching upstream `vcs/patch.ts`)
/// instead of discarding the entire diff map.
async fn batch_patches(
    directory: &Path,
    reference: &str,
    target: Option<&str>,
    context: u32,
    limit: usize,
) -> Result<HashMap<String, String>, ApiError> {
    let unified = format!("--unified={context}");
    let output = run_git(directory, &patch_args(&unified, reference, target), limit).await?;
    if !output.truncated && !output.ok() {
        return Err(git_failure("git diff", &output));
    }
    Ok(split_patch(&output.text(), output.truncated))
}

fn split_patch(text: &str, drop_last: bool) -> HashMap<String, String> {
    let mut chunks: HashMap<String, String> = HashMap::new();
    let mut current: Option<(String, usize)> = None;
    let mut offset = 0;
    for line in text.split_inclusive('\n') {
        if line.starts_with("diff --git ") {
            let header = line.trim_end_matches(['\r', '\n']).to_owned();
            if let Some((previous, start)) = current.replace((header, offset)) {
                chunks.insert(previous, text[start..offset].to_owned());
            }
        }
        offset += line.len();
    }
    if !drop_last && let Some((header, start)) = current {
        chunks.insert(header, text[start..offset].to_owned());
    }
    chunks
}

fn header_for(file: &str) -> String {
    format!("diff --git a/{file} b/{file}")
}

/// Resolve a root-relative git path without escaping the repository.
pub(super) fn confined(root: &Path, file: &str) -> Option<PathBuf> {
    if file.is_empty() || file.contains('\0') {
        return None;
    }
    let relative = Path::new(file);
    if relative.is_absolute()
        || relative
            .components()
            .any(|component| matches!(component, std::path::Component::ParentDir))
    {
        return None;
    }
    Some(root.join(relative))
}

/// Patch text for one untracked file, produced by `git diff --no-index`.
async fn untracked_patch(
    root: &Path,
    file: &str,
    context: u32,
    limit: usize,
) -> Result<String, ApiError> {
    if file.ends_with('/') || confined(root, file).is_none() {
        return Ok(String::new());
    }
    let unified = format!("--unified={context}");
    let output = run_git(
        root,
        &[
            "-c",
            "core.quotepath=false",
            "diff",
            "--no-index",
            "--patch",
            "--no-ext-diff",
            "--no-renames",
            &unified,
            "--",
            "/dev/null",
            file,
        ],
        limit,
    )
    .await?;
    if output.truncated {
        return Ok(String::new());
    }
    // `git diff --no-index` exits 1 when the files differ.
    if !matches!(output.code, Some(0 | 1)) {
        return Err(git_failure("git diff --no-index", &output));
    }
    Ok(output.text())
}

/// Line statistics for an untracked file. Binary files and files above the
/// size cap report zero, matching `git --numstat`'s `-` entries.
pub(super) async fn untracked_stat(root: &Path, file: &str) -> (u64, u64) {
    if file.ends_with('/') {
        return (0, 0);
    }
    let Some(path) = confined(root, file) else {
        return (0, 0);
    };
    let Ok(metadata) = tokio::fs::metadata(&path).await else {
        return (0, 0);
    };
    if !metadata.is_file() || metadata.len() > MAX_STAT_BYTES {
        return (0, 0);
    }
    let Ok(mut handle) = tokio::fs::File::open(&path).await else {
        return (0, 0);
    };
    let mut buffer = vec![0_u8; 64 * 1024];
    let mut newlines = 0_u64;
    let mut total = 0_u64;
    let mut last = None;
    let mut scanned = 0_usize;
    loop {
        match handle.read(&mut buffer).await {
            Ok(0) => break,
            Ok(read) => {
                let window = &buffer[..read];
                if scanned < 8000 {
                    let probe = window.len().min(8000 - scanned);
                    if window[..probe].contains(&0) {
                        return (0, 0);
                    }
                    scanned += read;
                }
                let parts = window.split(|byte| *byte == b'\n').count() - 1;
                newlines += u64::try_from(parts).unwrap_or(0);
                total += u64::try_from(read).unwrap_or(0);
                last = window.last().copied();
            }
            Err(_) => return (0, 0),
        }
    }
    if total == 0 {
        return (0, 0);
    }
    let additions = if last == Some(b'\n') {
        newlines
    } else {
        newlines + 1
    };
    (additions, 0)
}

const MAX_INLINE_UNTRACKED_PATCHES: usize = 40;
const MAX_UNTRACKED_STAT_FILES: usize = 128;
const UNTRACKED_STAT_CONCURRENCY: usize = 8;

/// Concurrent, bounded line-count scan for untracked files.
pub(super) async fn untracked_stats_batch(
    root: &Path,
    files: &[String],
) -> HashMap<String, (u64, u64)> {
    stream::iter(files.iter().take(MAX_UNTRACKED_STAT_FILES).cloned())
        .map(|file| async move {
            let stat = untracked_stat(root, &file).await;
            (file, stat)
        })
        .buffer_unordered(UNTRACKED_STAT_CONCURRENCY)
        .collect()
        .await
}

async fn resolve_review_refs(
    directory: &Path,
    mode: &str,
    base: Option<&str>,
    head: bool,
) -> Result<Option<(Option<String>, Option<String>)>, ApiError> {
    match mode {
        "working" => Ok(Some((head.then(|| "HEAD".to_owned()), None))),
        "branch" if !head => Ok(Some((None, None))),
        _ if !head => Ok(None),
        _ => {
            let base = match base {
                Some(base) => Some(base.to_owned()),
                None => default_branch(directory)
                    .await?
                    .map(|branch| branch.reference),
            };
            let Some(base) = base else {
                return Err(ApiError::service_unavailable("No review base available"));
            };
            let Some(merge_base) = merge_base(directory, &base).await? else {
                return Err(ApiError::service_unavailable(format!(
                    "No merge base available for {base}"
                )));
            };
            let target = (mode == "committed").then(|| "HEAD".to_owned());
            Ok(Some((Some(merge_base), target)))
        }
    }
}

pub(super) async fn diff_rows(
    directory: &Path,
    root: &Path,
    mode: &str,
    base: Option<&str>,
    context: u32,
    untracked: &str,
) -> Result<Vec<Value>, ApiError> {
    let head = has_head(directory).await?;
    let Some((reference, target)) = resolve_review_refs(directory, mode, base, head).await? else {
        return Ok(Vec::new());
    };
    let target = target.as_deref();

    let mut items: Vec<Change> = Vec::new();
    let mut stats: HashMap<String, (u64, u64)> = HashMap::new();
    let mut patches: HashMap<String, String> = HashMap::new();

    if let Some(reference) = reference.as_deref() {
        if target.is_none() {
            let (names, st, pt, untracked_items) = tokio::try_join!(
                diff_names(directory, reference, None),
                numstat(directory, reference, None),
                batch_patches(directory, reference, None, context, MAX_DIFF_BYTES),
                status_changes(directory, untracked),
            )?;
            items.extend(names);
            stats = st;
            patches = pt;
            for change in untracked_items {
                if change.status == "added" {
                    items.push(change);
                }
            }
        } else {
            let (names, st, pt) = tokio::try_join!(
                diff_names(directory, reference, target),
                numstat(directory, reference, target),
                batch_patches(directory, reference, target, context, MAX_DIFF_BYTES),
            )?;
            items.extend(names);
            stats = st;
            patches = pt;
        }
    } else if target.is_none() {
        items.extend(status_changes(directory, untracked).await?);
    }

    let mut seen = std::collections::HashSet::new();
    items.retain(|item| seen.insert(item.file.clone()));
    items.sort_by(|a, b| a.file.cmp(&b.file));

    let untracked_files: Vec<String> = items
        .iter()
        .filter(|item| !stats.contains_key(&item.file) && item.status == "added")
        .map(|item| item.file.clone())
        .collect();
    let untracked_counts = untracked_stats_batch(root, &untracked_files).await;

    let mut total = 0_usize;
    let mut inline_untracked = 0_usize;
    let mut capped = false;
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        let (additions, deletions) = match stats.get(&item.file) {
            Some(stat) => *stat,
            None if item.status == "added" => {
                untracked_counts.get(&item.file).copied().unwrap_or((0, 0))
            }
            None => (0, 0),
        };
        let header = header_for(&item.file);
        let patch = if capped {
            String::new()
        } else if let Some(batched) = patches.get(&header) {
            batched.clone()
        } else if (reference.is_none() || item.status == "added")
            && inline_untracked < MAX_INLINE_UNTRACKED_PATCHES
        {
            inline_untracked += 1;
            untracked_patch(
                root,
                &item.file,
                context,
                MAX_DIFF_BYTES
                    .saturating_sub(total)
                    .min(MAX_FILE_PATCH_BYTES),
            )
            .await?
        } else {
            String::new()
        };
        total = total.saturating_add(patch.len());
        if total >= MAX_DIFF_BYTES {
            capped = true;
        }
        rows.push(json!({
            "file": item.file,
            "patch": patch,
            "additions": additions,
            "deletions": deletions,
            "status": item.status,
        }));
    }
    Ok(rows)
}

async fn git_file_diff(
    root: &Path,
    extra: &[&str],
    context: u32,
    file: &str,
    fallback_untracked: bool,
) -> Result<String, ApiError> {
    let unified = format!("--unified={context}");
    let mut args = vec![
        "-c",
        "core.quotepath=false",
        "diff",
        "--patch",
        "--no-ext-diff",
        "--no-renames",
        &unified,
    ];
    args.extend_from_slice(extra);
    args.extend(["--", file]);
    let output = run_git(root, &args, MAX_FILE_PATCH_BYTES).await?;
    if !output.ok() {
        return Err(git_failure("git diff", &output));
    }
    let text = output.text();
    if fallback_untracked && text.is_empty() {
        untracked_patch(root, file, context, MAX_FILE_PATCH_BYTES).await
    } else {
        Ok(text)
    }
}

/// Patch for a single file (supports `working`, `staged`, `unstaged`, `branch`,
/// `committed`) with full context by default so UI Expand All works cleanly.
pub(super) async fn single_file_patch(
    directory: &Path,
    root: &Path,
    file: &str,
    mode: &str,
    base: Option<&str>,
    context: u32,
) -> Result<Value, ApiError> {
    if confined(root, file).is_none() {
        return Err(ApiError::new(
            400,
            "InvalidRequestError",
            format!("Invalid file path: {file}"),
        ));
    }
    let head = has_head(directory).await?;
    let patch = match mode {
        "staged" if head => {
            git_file_diff(root, &["--cached", "HEAD"], context, file, false).await?
        }
        "staged" => git_file_diff(root, &["--cached"], context, file, false).await?,
        "unstaged" => git_file_diff(root, &[], context, file, true).await?,
        "branch" | "committed" if head => {
            let base = match base {
                Some(b) => Some(b.to_owned()),
                None => default_branch(directory).await?.map(|b| b.reference),
            };
            let Some(base) = base else {
                return Err(ApiError::service_unavailable("No review base available"));
            };
            let Some(mb) = merge_base(directory, &base).await? else {
                return Err(ApiError::service_unavailable(format!(
                    "No merge base available for {base}"
                )));
            };
            let extra: Vec<&str> = if mode == "committed" {
                vec![&mb, "HEAD"]
            } else {
                vec![&mb]
            };
            git_file_diff(root, &extra, context, file, false).await?
        }
        _ if head => git_file_diff(root, &["HEAD"], context, file, true).await?,
        _ => untracked_patch(root, file, context, MAX_FILE_PATCH_BYTES).await?,
    };
    Ok(json!({
        "file": file,
        "patch": patch,
        "context": context,
    }))
}

#[cfg(test)]
mod tests {
    use super::split_patch;

    #[test]
    fn split_patch_keeps_complete_chunks_when_truncated() {
        let sample = "diff --git a/one.rs b/one.rs\n@@ -1 +1 @@\n-a\n+b\ndiff --git a/two.rs b/two.rs\n@@ -1 +1 @@\n-cut";
        let kept = split_patch(sample, true);
        assert!(kept.contains_key("diff --git a/one.rs b/one.rs"));
        assert!(!kept.contains_key("diff --git a/two.rs b/two.rs"));
        let all = split_patch(sample, false);
        assert_eq!(all.len(), 2);
    }
}
