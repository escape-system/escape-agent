//! Unified-diff metadata for `edit`, `patch`, and `symbol_edit`.
//!
//! Uses `similar::TextDiff::from_lines` (Myers, linear memory) and emits
//! standard unified hunks with 3 lines of surrounding context.

use serde_json::{Value, json};
use similar::{ChangeTag, TextDiff};

const CONTEXT_RADIUS: usize = 3;

pub fn file_diff(file: &str, before: &str, after: &str, status: &str) -> Value {
    let diff = TextDiff::from_lines(before, after);
    let mut additions = 0usize;
    let mut deletions = 0usize;
    for change in diff.iter_all_changes() {
        match change.tag() {
            ChangeTag::Insert => additions += 1,
            ChangeTag::Delete => deletions += 1,
            ChangeTag::Equal => {}
        }
    }

    let mut unified = diff.unified_diff();
    unified.context_radius(CONTEXT_RADIUS).header(file, file);
    let patch = unified.to_string();

    json!({
        "file": file,
        "patch": patch,
        "status": status,
        "additions": additions,
        "deletions": deletions,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fmt::Write as _;

    #[test]
    fn emits_multi_hunk_unified_diff_for_large_file() {
        let mut before = String::new();
        let mut after = String::new();
        for idx in 1..=2_600 {
            let _ = writeln!(before, "line {idx}");
            if idx == 10 {
                let _ = writeln!(after, "line 10 changed");
            } else if idx == 2_500 {
                let _ = writeln!(after, "line 2500 changed");
            } else {
                let _ = writeln!(after, "line {idx}");
            }
        }
        let result = file_diff("big.rs", &before, &after, "modified");
        assert_eq!(result["file"], "big.rs");
        assert_eq!(result["status"], "modified");
        assert_eq!(result["additions"], 2);
        assert_eq!(result["deletions"], 2);
        let patch = result["patch"].as_str().expect("patch string");
        assert!(patch.starts_with("--- big.rs\n+++ big.rs\n"), "{patch}");
        assert_eq!(
            patch.matches("@@ ").count(),
            2,
            "unchanged stretch should collapse into two hunks: {patch}"
        );
        assert!(patch.contains("-line 10\n+line 10 changed\n"), "{patch}");
        assert!(
            patch.contains("-line 2500\n+line 2500 changed\n"),
            "{patch}"
        );
        assert!(!patch.contains("line 1000\n"), "{patch}");
    }

    #[test]
    fn identical_inputs_report_zero_changes_and_empty_patch() {
        let result = file_diff("same.rs", "a\nb\n", "a\nb\n", "modified");
        assert_eq!(result["additions"], 0);
        assert_eq!(result["deletions"], 0);
        assert_eq!(result["patch"], "");
    }
}
