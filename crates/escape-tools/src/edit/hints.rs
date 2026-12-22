use std::fmt::Write as _;

use super::matching::{Line, Span, split_view_lines};
use crate::util;

pub(super) const NO_MATCH_PREVIEW_LINES: usize = 20;

pub(super) fn match_line_numbers(source: &str, spans: &[Span]) -> String {
    let mut lines = Vec::new();
    for span in spans {
        let offset = span.start.min(source.len());
        let line = memchr::memchr_iter(b'\n', &source.as_bytes()[..offset]).count() + 1;
        if lines.last() != Some(&line) {
            lines.push(line);
        }
    }
    if lines.is_empty() {
        return String::new();
    }
    let shown: Vec<String> = lines.iter().take(10).map(usize::to_string).collect();
    if lines.len() > 10 {
        format!(" (lines: {}, +{} more)", shown.join(", "), lines.len() - 10)
    } else {
        format!(" (lines: {})", shown.join(", "))
    }
}

pub(super) fn closest_context_hint(view: &str, old_string: &str, path: &str) -> Option<String> {
    let lines = split_view_lines(view);
    if lines.is_empty() {
        return None;
    }

    let mut candidates: Vec<&str> = old_string
        .lines()
        .map(str::trim)
        .filter(|l| l.len() >= 4)
        .collect();
    if candidates.is_empty() {
        candidates = old_string
            .lines()
            .map(str::trim)
            .filter(|l| l.len() >= 2)
            .collect();
    }
    candidates.sort_by_key(|l| std::cmp::Reverse(l.len()));

    let mut anchor_idx = None;
    for needle in candidates.into_iter().take(6) {
        let norm_needle = util::normalize_text(needle).to_lowercase();
        if let Some((idx, _)) = lines.iter().enumerate().find(|(_, line)| {
            let norm_line = util::normalize_text(line.text.trim()).to_lowercase();
            !norm_line.is_empty()
                && (norm_line.contains(&norm_needle) || norm_needle.contains(&norm_line))
        }) {
            anchor_idx = Some(idx);
            break;
        }
    }
    if anchor_idx.is_none() {
        anchor_idx = fuzzy_anchor_line(&lines, old_string);
    }

    let Some(idx) = anchor_idx else {
        let end = NO_MATCH_PREVIEW_LINES.min(lines.len());
        let mut snippet = String::new();
        for (line_idx, line) in lines[..end].iter().enumerate() {
            let _ = write!(snippet, "\n{}: {}", line_idx + 1, line.text);
        }
        let header = if lines.len() > end {
            format!("first {end} of {} lines", lines.len())
        } else {
            format!(
                "{} {}",
                lines.len(),
                if lines.len() == 1 { "line" } else { "lines" }
            )
        };
        return Some(format!(
            "\n\nNo close match found. Preview of {path} ({header}, omit the `N: ` prefix when copying):{snippet}"
        ));
    };
    let start = idx.saturating_sub(3);
    let end = (idx + 4).min(lines.len());
    let mut snippet = String::new();
    for (line_idx, line) in lines[start..end].iter().enumerate() {
        let line_no = start + line_idx + 1;
        let _ = write!(snippet, "\n{line_no}: {}", line.text);
    }
    Some(format!(
        "\n\nClosest matching lines in {path} (lines {}-{}, omit the `N: ` prefix when copying):{snippet}",
        start + 1,
        end
    ))
}

fn fuzzy_anchor_line(lines: &[Line<'_>], old_string: &str) -> Option<usize> {
    let needle_tokens: std::collections::BTreeSet<String> = extract_hint_tokens(old_string);
    if needle_tokens.is_empty() {
        return None;
    }
    let min_hits = if needle_tokens.len() <= 2 { 1 } else { 2 };
    let mut best: Option<(usize, usize)> = None;
    for (idx, line) in lines.iter().enumerate() {
        let trimmed = line.text.trim();
        if trimmed.is_empty() {
            continue;
        }
        let line_tokens = extract_hint_tokens(trimmed);
        let mut hits = 0usize;
        let mut score = 0usize;
        for tok in needle_tokens.intersection(&line_tokens) {
            hits += 1;
            score += tok.len();
        }
        let has_distinctive_match = hits >= min_hits
            || (hits == 1
                && needle_tokens
                    .intersection(&line_tokens)
                    .any(|tok| tok.len() >= 6));
        if has_distinctive_match && best.is_none_or(|(best_score, _)| score > best_score) {
            best = Some((score, idx));
        }
    }
    best.map(|(_, idx)| idx)
}

fn extract_hint_tokens(text: &str) -> std::collections::BTreeSet<String> {
    util::normalize_text(text)
        .split(|c: char| !c.is_alphanumeric() && c != '_')
        .filter(|tok| tok.len() >= 3)
        .map(str::to_ascii_lowercase)
        .collect()
}
