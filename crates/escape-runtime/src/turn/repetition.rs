//! Repetition Guard: detects degenerate model token repetition loops (Hermes `repetition_guard` port).
//!
//! A model in a degenerate repetition loop can spend its entire output budget echoing
//! one fragment. Naive length continuations then endlessly re-request continuation,
//! corrupting context and burning tokens. This guard detects repetition-dominated
//! text before continuation.

use std::collections::HashMap;

const MIN_FRAGMENT_LENGTH: usize = 400;
const REPEAT_WINDOW: usize = 60;
const MIN_REPEAT_COUNT: usize = 4;

/// Returns true when a contiguous run or set of repeating segments covers at least half of `text`.
#[must_use]
pub fn is_repetition_dominated(text: &str) -> bool {
    let char_count = text.chars().count();
    if char_count < MIN_FRAGMENT_LENGTH {
        return false;
    }

    if line_repetition_dominated(text, char_count) {
        return true;
    }

    window_repetition_dominated(text, char_count)
}

/// Checks if repeated lines dominate at least 50% of the character count.
fn line_repetition_dominated(text: &str, total_chars: usize) -> bool {
    let mut line_counts: HashMap<&str, usize> = HashMap::new();
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.len() >= 10 {
            *line_counts.entry(trimmed).or_insert(0) += 1;
        }
    }

    let threshold = total_chars / 2;
    for (line, count) in line_counts {
        if count >= MIN_REPEAT_COUNT {
            let contribution = line.chars().count() * count;
            if contribution >= threshold {
                return true;
            }
        }
    }

    false
}

/// Checks if a sliding 60-character window repeats frequently enough to cover >= 50% of the text.
fn window_repetition_dominated(text: &str, total_chars: usize) -> bool {
    if total_chars < REPEAT_WINDOW * MIN_REPEAT_COUNT {
        return false;
    }

    let char_starts: Vec<usize> = text.char_indices().map(|(idx, _)| idx).collect();
    if char_starts.len() < REPEAT_WINDOW {
        return false;
    }
    let last_start = char_starts.len() - REPEAT_WINDOW;
    // Track (non-empty count, last char index seen, non-overlapping characters covered).
    let mut windows: HashMap<&str, (usize, usize, usize)> =
        HashMap::with_capacity(last_start.min(4096) + 1);
    for i in 0..=last_start {
        let byte_start = char_starts[i];
        let byte_end = char_starts
            .get(i + REPEAT_WINDOW)
            .copied()
            .unwrap_or(text.len());
        let slice = &text[byte_start..byte_end];
        let entry = windows.entry(slice).or_insert((0, 0, 0));
        if entry.0 == 0 {
            entry.0 = 1;
            entry.1 = i;
            entry.2 = REPEAT_WINDOW;
        } else {
            let advance = (i - entry.1).min(REPEAT_WINDOW);
            entry.0 += 1;
            entry.1 = i;
            entry.2 += advance;
        }
    }

    let min_covered = total_chars / 2;
    windows
        .into_values()
        .any(|(count, _, covered)| count >= MIN_REPEAT_COUNT && covered >= min_covered)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_text_is_never_dominated() {
        assert!(!is_repetition_dominated(
            "short repeating text short repeating text"
        ));
    }

    #[test]
    fn natural_text_with_slight_repetition_is_not_dominated() {
        let text = "
            In software engineering, testing is critical.
            We write unit tests to verify behavior and avoid regression.
            Integration tests verify that subsystems work together properly.
            Every test should be deterministic, offline, and run quickly.
            Testing is critical, and we must always maintain tests.
        "
        .repeat(10);
        assert!(!is_repetition_dominated(&text));
    }

    #[test]
    fn catches_degenerate_repeating_line() {
        let bad_line = "let value = compute_something_very_important();\n";
        let bad_text = bad_line.repeat(30); // 30 * ~48 chars = ~1440 chars
        assert!(is_repetition_dominated(&bad_text));
    }

    #[test]
    fn catches_degenerate_repeating_paragraph() {
        let para = "The quick brown fox jumps over the lazy dog and runs around the block repeatedly until dawn.\n";
        let text = para.repeat(15);
        assert!(is_repetition_dominated(&text));
    }

    #[test]
    fn catches_exact_period_60_repeat_without_sample_blindspot() {
        // Prefix offsets alignment so fixed grid stepping could previously miss a 60-char loop.
        let unit = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789ab\n";
        let text = format!("Header sentence.\n{}", unit.repeat(25));
        assert!(is_repetition_dominated(&text));
    }
}
