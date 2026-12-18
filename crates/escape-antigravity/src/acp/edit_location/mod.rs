//! Pre-edit snippet placement and compact unified diff generation for Antigravity ACP.
//!
//! Antigravity's `replace_file_content` / `multi_replace_file_content` emit bare
//! `TargetContent` / `ReplacementContent` snippets and only treat `StartLine` as
//! a search hint. While the edit is still pending approval, we locate the unique
//! match on disk (`<= 1 MiB`) and shift hunk headers to exact 1-based line numbers.

mod diff;

#[cfg(test)]
mod tests;

use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

use super::client::confine_path_with_cwd;
use super::protocol::ToolCallLocation;
use diff::{DiffHunk, build_chunk_hunks, format_hunks, shift_placed_hunks};

const PRE_EDIT_FILE_LIMIT: u64 = 1024 * 1024;
const EDIT_DIFF_BUDGET: usize = 1_000;
const EDIT_TEXT_BUDGET: usize = 256 * 1024;
pub(super) const SNIPPET_LABEL: &str = " snippet, line unknown";
const TOOL_TEXT_TRUNCATED: &str = "[Earlier output truncated]\n\n";

/// Result of converting an Antigravity edit payload into a unified diff preview.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditDiffPreview {
    /// Unified diff patch (either line-placed or labeled `snippet, line unknown`).
    Patch {
        /// Formatted patch text (`--- path\n+++ path\n@@ ... @@`).
        text: String,
        /// True when chunks could not be anchored to the pre-edit file.
        is_snippet: bool,
    },
    /// Edit was valid but too large or ambiguous to render safely in live previews.
    Omitted,
}

#[derive(Debug, Clone)]
pub(super) struct NormalizedChunk {
    pub target: String,
    pub replacement: String,
    pub start_line: Option<usize>,
    pub end_line: Option<usize>,
}

/// Reads a regular, non-symlink pre-edit UTF-8 file up to 1 MiB for snippet matching.
#[must_use]
pub fn read_pre_edit_file(path: &Path) -> Option<String> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > PRE_EDIT_FILE_LIMIT {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// Reads a pre-edit UTF-8 file only if it resolves cleanly inside `roots` (blocking
/// cross-workspace access and ancestor symlinks escaping `roots`).
#[must_use]
pub fn read_pre_edit_file_confined(
    roots: &[PathBuf],
    cwd: Option<&Path>,
    path: &str,
) -> Option<String> {
    if roots.is_empty() {
        return None;
    }
    let resolved = confine_path_with_cwd(roots, cwd, path).ok()?;
    read_pre_edit_file(&resolved)
}

/// True when `patch` contains unplaced `snippet, line unknown` hunk markers.
#[must_use]
pub fn is_snippet_patch(patch: &str) -> bool {
    patch
        .lines()
        .find(|line| line.starts_with("@@ "))
        .is_some_and(|line| line.ends_with(SNIPPET_LABEL))
}

/// Computes a unified diff preview from `raw_input`, `locations`, and optional `pre_edit_text`.
#[must_use]
pub fn antigravity_edit_patch(
    path: &str,
    raw_input: Option<&Value>,
    locations: Option<&[ToolCallLocation]>,
    pre_edit_text: Option<&str>,
) -> Option<EditDiffPreview> {
    let raw = raw_input?;
    if contains_truncated_marker(raw) {
        return Some(EditDiffPreview::Omitted);
    }
    let chunks = parse_chunks(raw, locations)?;
    if chunks.is_empty() {
        return None;
    }
    let total_text: usize = chunks
        .iter()
        .map(|c| c.target.len() + c.replacement.len())
        .sum();
    if total_text > EDIT_TEXT_BUDGET {
        return Some(EditDiffPreview::Omitted);
    }

    let normalized_file = pre_edit_text.map(|s| s.replace("\r\n", "\n"));
    let mut budget = EDIT_DIFF_BUDGET;
    let mut placed: Vec<(usize, Vec<DiffHunk>)> = Vec::new();
    let mut snippets: Vec<DiffHunk> = Vec::new();

    for chunk in &chunks {
        let Some(hunks) = build_chunk_hunks(chunk, budget) else {
            return Some(EditDiffPreview::Omitted);
        };
        let chunk_changed: usize = hunks.iter().map(|h| h.changed).sum();
        if chunk_changed > budget {
            return Some(EditDiffPreview::Omitted);
        }
        budget -= chunk_changed;

        let anchor = normalized_file.as_deref().and_then(|file| {
            let target_lf = chunk.target.replace("\r\n", "\n");
            unique_whole_line_start(file, &target_lf, chunk.start_line, chunk.end_line)
        });
        match anchor {
            Some(line) => placed.push((line, hunks)),
            None => snippets.extend(hunks),
        }
    }

    if !placed.is_empty() && !snippets.is_empty() {
        return Some(EditDiffPreview::Omitted);
    }
    if placed.is_empty() && snippets.is_empty() {
        return None;
    }

    if !placed.is_empty() {
        placed.sort_by_key(|(line, _)| *line);
        let overlaps = placed.windows(2).any(|pair| {
            let (line_a, ref hunks_a) = pair[0];
            let (line_b, ref hunks_b) = pair[1];
            let end_excl_a = hunks_a
                .iter()
                .map(|h| line_a + h.old_start - 1 + h.old_len)
                .max()
                .unwrap_or(line_a);
            let start_b = hunks_b.first().map_or(line_b, |h| line_b + h.old_start - 1);
            end_excl_a > start_b
        });
        if overlaps {
            return Some(EditDiffPreview::Omitted);
        }
        let shifted = shift_placed_hunks(&placed);
        let text = format_hunks(path, &shifted, false);
        return if text.is_empty() {
            None
        } else {
            Some(EditDiffPreview::Patch {
                text,
                is_snippet: false,
            })
        };
    }

    let text = format_hunks(path, &snippets, true);
    if text.is_empty() {
        None
    } else {
        Some(EditDiffPreview::Patch {
            text,
            is_snippet: true,
        })
    }
}

fn contains_truncated_marker(val: &Value) -> bool {
    match val {
        Value::String(s) => s.starts_with(TOOL_TEXT_TRUNCATED),
        Value::Array(arr) => arr.iter().any(contains_truncated_marker),
        Value::Object(obj) => obj.values().any(contains_truncated_marker),
        _ => false,
    }
}

fn parse_chunks(
    raw: &Value,
    locations: Option<&[ToolCallLocation]>,
) -> Option<Vec<NormalizedChunk>> {
    let obj = raw.as_object()?;
    let announced = locations.and_then(|locs| {
        locs.first()
            .and_then(|l| l.line)
            .and_then(|n| usize::try_from(n).ok())
            .filter(|&n| n >= 1)
    });
    if let Some(arr) =
        field_ci(obj, "ReplacementChunks", "replacement_chunks").and_then(Value::as_array)
    {
        let mut out = Vec::with_capacity(arr.len());
        for entry in arr {
            out.push(parse_single_chunk(entry.as_object()?, None)?);
        }
        return Some(out);
    }
    Some(vec![parse_single_chunk(obj, announced)?])
}

fn parse_single_chunk(
    obj: &Map<String, Value>,
    fallback_start: Option<usize>,
) -> Option<NormalizedChunk> {
    let target = field_ci(obj, "TargetContent", "target_content")?
        .as_str()?
        .to_owned();
    let replacement = field_ci(obj, "ReplacementContent", "replacement_content")?
        .as_str()?
        .to_owned();
    let start_line = positive_line(field_ci(obj, "StartLine", "start_line")).or(fallback_start);
    let end_line = positive_line(field_ci(obj, "EndLine", "end_line"));
    Some(NormalizedChunk {
        target,
        replacement,
        start_line,
        end_line,
    })
}

fn field_ci<'a>(obj: &'a Map<String, Value>, pascal: &str, snake: &str) -> Option<&'a Value> {
    match obj.get(pascal) {
        Some(val) if !val.is_null() => Some(val),
        _ => obj.get(snake).filter(|val| !val.is_null()),
    }
}

fn positive_line(val: Option<&Value>) -> Option<usize> {
    let raw = val?.as_u64()?;
    usize::try_from(raw).ok().filter(|&n| n >= 1)
}

fn unique_whole_line_start(
    text: &str,
    snippet: &str,
    from: Option<usize>,
    to: Option<usize>,
) -> Option<usize> {
    if snippet.is_empty() {
        return None;
    }
    let min_line = from.unwrap_or(1);
    let max_line = to.unwrap_or(usize::MAX);
    let mut found: Option<(usize, bool)> = None;
    let mut line = 1_usize;
    let mut line_start = 0_usize;
    let mut cursor = 0_usize;

    while let Some(rel) = text[cursor..].find(snippet) {
        let idx = cursor + rel;
        while let Some(nl_rel) = text[line_start..idx].find('\n') {
            line += 1;
            line_start += nl_rel + 1;
        }
        if line > max_line {
            break;
        }
        cursor = idx + text[idx..].chars().next().map_or(1, char::len_utf8);
        if line < min_line {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let end = idx + snippet.len();
        let whole = idx == line_start
            && (end == text.len()
                || snippet.ends_with('\n')
                || text.as_bytes().get(end) == Some(&b'\n'));
        found = Some((line, whole));
    }
    found.filter(|(_, whole)| *whole).map(|(line, _)| line)
}
