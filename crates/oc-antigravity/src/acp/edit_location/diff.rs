use std::fmt::Write as _;

use super::{NormalizedChunk, SNIPPET_LABEL};

#[derive(Debug, Clone)]
pub(super) struct DiffHunk {
    pub old_start: usize,
    pub old_len: usize,
    pub new_start: usize,
    pub new_len: usize,
    pub lines: Vec<String>,
    pub changed: usize,
}

#[derive(Clone, Copy)]
enum DiffOp<'a> {
    Eq(&'a str),
    Del(&'a str),
    Add(&'a str),
}

pub(super) fn build_chunk_hunks(chunk: &NormalizedChunk, budget: usize) -> Option<Vec<DiffHunk>> {
    let target_ends_line = chunk.target.ends_with('\n');
    let ambiguous = if chunk.replacement.is_empty() {
        !target_ends_line
    } else {
        target_ends_line != chunk.replacement.ends_with('\n')
    };
    if ambiguous {
        return None;
    }
    let before = chunk.target.replace("\r\n", "\n");
    let after = chunk.replacement.replace("\r\n", "\n");
    if before == after {
        return Some(Vec::new());
    }
    let before_lines = split_diff_lines(&before);
    let after_lines = split_diff_lines(&after);
    if before_lines.len().abs_diff(after_lines.len()) > budget {
        return None;
    }
    let ops = lcs_line_diff(&before_lines, &after_lines)?;
    let changed_count = ops.iter().filter(|op| !matches!(op, DiffOp::Eq(_))).count();
    if changed_count > budget || changed_count == 0 {
        return None;
    }
    Some(group_into_hunks(&ops, 3))
}

fn split_diff_lines(text: &str) -> Vec<&str> {
    if text.is_empty() {
        return Vec::new();
    }
    let trimmed = text.strip_suffix('\n').unwrap_or(text);
    if trimmed.is_empty() {
        return vec![""];
    }
    trimmed.split('\n').collect()
}

fn lcs_line_diff<'a>(before: &[&'a str], after: &[&'a str]) -> Option<Vec<DiffOp<'a>>> {
    let n = before.len();
    let m = after.len();
    if n.saturating_mul(m) > 200_000 {
        return None;
    }
    let mut dp = vec![0_u32; (n + 1) * (m + 1)];
    let cols = m + 1;
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            dp[i * cols + j] = if before[i] == after[j] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }
    let mut ops = Vec::with_capacity(n + m);
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if before[i] == after[j] {
            ops.push(DiffOp::Eq(before[i]));
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            ops.push(DiffOp::Del(before[i]));
            i += 1;
        } else {
            ops.push(DiffOp::Add(after[j]));
            j += 1;
        }
    }
    while i < n {
        ops.push(DiffOp::Del(before[i]));
        i += 1;
    }
    while j < m {
        ops.push(DiffOp::Add(after[j]));
        j += 1;
    }
    Some(ops)
}

fn group_into_hunks(ops: &[DiffOp<'_>], context: usize) -> Vec<DiffHunk> {
    let change_indices: Vec<usize> = ops
        .iter()
        .enumerate()
        .filter_map(|(idx, op)| (!matches!(op, DiffOp::Eq(_))).then_some(idx))
        .collect();
    if change_indices.is_empty() {
        return Vec::new();
    }

    let mut ranges: Vec<(usize, usize)> = Vec::new();
    for idx in change_indices {
        let start = idx.saturating_sub(context);
        let end = (idx + context + 1).min(ops.len());
        if let Some((_, prev_end)) = ranges.last_mut()
            && start <= *prev_end
        {
            *prev_end = (*prev_end).max(end);
            continue;
        }
        ranges.push((start, end));
    }

    let mut hunks = Vec::with_capacity(ranges.len());
    for (start, end) in ranges {
        let mut old_line = 1_usize;
        let mut new_line = 1_usize;
        for op in &ops[..start] {
            match op {
                DiffOp::Eq(_) => {
                    old_line += 1;
                    new_line += 1;
                }
                DiffOp::Del(_) => old_line += 1,
                DiffOp::Add(_) => new_line += 1,
            }
        }
        let mut old_len = 0_usize;
        let mut new_len = 0_usize;
        let mut changed = 0_usize;
        let mut lines = Vec::with_capacity(end - start);
        for op in &ops[start..end] {
            match op {
                DiffOp::Eq(s) => {
                    old_len += 1;
                    new_len += 1;
                    lines.push(format!(" {s}"));
                }
                DiffOp::Del(s) => {
                    old_len += 1;
                    changed += 1;
                    lines.push(format!("-{s}"));
                }
                DiffOp::Add(s) => {
                    new_len += 1;
                    changed += 1;
                    lines.push(format!("+{s}"));
                }
            }
        }
        hunks.push(DiffHunk {
            old_start: old_line,
            old_len,
            new_start: new_line,
            new_len,
            lines,
            changed,
        });
    }
    hunks
}

pub(super) fn shift_placed_hunks(placed: &[(usize, Vec<DiffHunk>)]) -> Vec<DiffHunk> {
    let mut out = Vec::new();
    let mut prior_chunks_shift: isize = 0;
    for (line, hunks) in placed {
        let mut chunk_delta: isize = 0;
        for h in hunks {
            let old_start = h.old_start + line - 1;
            let raw_new = (h.new_start + line - 1).cast_signed() + prior_chunks_shift;
            let new_start = usize::try_from(raw_new.max(1)).unwrap_or(1);
            out.push(DiffHunk {
                old_start,
                old_len: h.old_len,
                new_start,
                new_len: h.new_len,
                lines: h.lines.clone(),
                changed: h.changed,
            });
            chunk_delta += h.new_len.cast_signed() - h.old_len.cast_signed();
        }
        prior_chunks_shift += chunk_delta;
    }
    out
}

pub(super) fn format_hunks(path: &str, hunks: &[DiffHunk], is_snippet: bool) -> String {
    if hunks.is_empty() {
        return String::new();
    }
    let mut out = String::new();
    let _ = writeln!(out, "--- {path}");
    let _ = writeln!(out, "+++ {path}");
    let suffix = if is_snippet { SNIPPET_LABEL } else { "" };
    for h in hunks {
        let _ = writeln!(
            out,
            "@@ -{},{} +{},{} @@{suffix}",
            h.old_start, h.old_len, h.new_start, h.new_len
        );
        for line in &h.lines {
            out.push_str(line);
            out.push('\n');
        }
    }
    out
}
