use serde_json::json;

use super::{FileCount, Hit, OutputMode, SearchOutcome};
use crate::ToolResult;

pub(super) fn format_search_output(
    mode: OutputMode,
    outcome: SearchOutcome,
    offset: usize,
) -> ToolResult {
    match (mode, outcome) {
        (
            OutputMode::Content,
            SearchOutcome::Content {
                hits,
                match_count,
                truncated,
            },
        ) => format_content_output(&hits, match_count, truncated, offset),
        (OutputMode::FilesWithMatches, SearchOutcome::Files { files, truncated }) => {
            format_files_output(files, truncated, offset)
        }
        (
            OutputMode::Count,
            SearchOutcome::Counts {
                files,
                total_matches,
                truncated,
            },
        ) => format_count_output(&files, total_matches, truncated, offset),
        _ => ToolResult::new(Some("No matches found".to_string()), None, None),
    }
}

fn format_content_output(
    hits: &[Hit],
    match_count: usize,
    truncated: bool,
    offset: usize,
) -> ToolResult {
    let mut lines = if match_count == 0 {
        vec!["No matches found".to_string()]
    } else if offset > 0 {
        vec![format!("Found {match_count} matches (offset {offset})")]
    } else {
        vec![format!("Found {match_count} matches")]
    };
    let mut current = String::new();
    for hit in hits {
        if current != hit.path {
            if !current.is_empty() {
                lines.push(String::new());
            }
            current.clone_from(&hit.path);
            lines.push(format!("{}:", hit.path));
        } else if hit.break_before {
            lines.push("  --".to_string());
        }
        if hit.is_context {
            lines.push(format!("  Line {}- {}", hit.line, hit.text));
        } else {
            lines.push(format!("  Line {}: {}", hit.line, hit.text));
        }
    }
    if truncated {
        lines.push(String::new());
        lines.push(format!(
            "(Results are truncated: showing {match_count} matches from offset {offset}. Use `offset: {}` or a more specific path/pattern.)",
            offset.saturating_add(match_count)
        ));
    }
    ToolResult::new(
        Some(lines.join("\n")),
        None,
        Some(json!({"matches": match_count, "truncated": truncated})),
    )
}

fn format_files_output(files: Vec<String>, truncated: bool, offset: usize) -> ToolResult {
    let count = files.len();
    let mut lines = if files.is_empty() {
        vec!["No matches found".to_string()]
    } else {
        let mut out = vec![format!("Found {count} matching files")];
        out.extend(files);
        out
    };
    if truncated {
        lines.push(String::new());
        lines.push(format!(
            "(Results are truncated: showing {count} files from offset {offset}. Use `offset: {}` or narrow `path`/`include`.)",
            offset.saturating_add(count)
        ));
    }
    ToolResult::new(
        Some(lines.join("\n")),
        None,
        Some(json!({"matches": count, "truncated": truncated})),
    )
}

fn format_count_output(
    files: &[FileCount],
    total_matches: usize,
    truncated: bool,
    offset: usize,
) -> ToolResult {
    let file_count = files.len();
    let mut lines = if files.is_empty() {
        vec!["No matches found".to_string()]
    } else {
        let mut out = vec![format!(
            "Found {total_matches} matches across {file_count} files"
        )];
        for entry in files {
            out.push(format!("  {}: {}", entry.path, entry.count));
        }
        out
    };
    if truncated {
        lines.push(String::new());
        lines.push(format!(
            "(Results are truncated: showing {file_count} files from offset {offset}. Use `offset: {}`.)",
            offset.saturating_add(file_count)
        ));
    }
    ToolResult::new(
        Some(lines.join("\n")),
        None,
        Some(json!({"matches": total_matches, "files": file_count, "truncated": truncated})),
    )
}
