//! `edit` tool: exact replacement with fallback matching tiers.
//!
//! Tiers, in order: raw bytes, LF-normalized text, Unicode-normalized text
//! (typographic quotes/dashes/spaces), and line-based `trimEnd` matching.
//! Offsets are remapped to the source and replacements reuse the matched
//! region's line endings.

mod hints;
mod matching;
#[cfg(test)]
mod tests;

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::read::MAX_FILE_BYTES;
use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};
use hints::{closest_context_hint, match_line_numbers};
use matching::{
    Span, find_line_occurrences, find_occurrences, find_unicode, find_unique_indented_occurrence,
    lf_view, to_source,
};

#[derive(Debug, Default, Clone, Copy)]
pub struct EditTool;

/// Refuse to load a target larger than [`MAX_FILE_BYTES`]: reading it whole
/// would blow the memory budget, and editing a prefix is never correct.
fn reject_oversized(path: &std::path::Path, display: &str) -> Result<(), ToolError> {
    let size = match std::fs::metadata(path) {
        Ok(metadata) => metadata.len(),
        // Let `read_file` produce the canonical not-found/permission message.
        Err(_) => return Ok(()),
    };
    if size > MAX_FILE_BYTES {
        return Err(ToolError::new(format!(
            "File too large to edit: {display} is {size} bytes, which exceeds the {MAX_FILE_BYTES} byte edit limit; use grep and a bounded rewrite instead"
        ))
        .with_metadata(json!({"code": "file_too_large", "size": size, "limit": MAX_FILE_BYTES})));
    }
    Ok(())
}

const UNAMBIGUOUS_HINT: &str = "Add more surrounding context to make oldString unique, or set replaceAll to true to replace every occurrence.";

#[async_trait]
impl Tool for EditTool {
    fn name(&self) -> &str {
        "edit"
    }

    fn description(&self) -> &str {
        "Edit the contents of a file by finding and replacing exact text. When editing text from Read output, preserve the exact indentation (tabs or spaces) and omit the line-number prefix, such as `1: `. Never include the prefix in oldString or newString. Write line breaks as \\n; the file's existing CRLF or LF line endings are matched and preserved. If there is no exact match, the edit retries while ignoring typographic quote, dash, and space variants, then trailing whitespace on each line. The edit fails if oldString is not found. By default, oldString must identify a UNIQUE location. Multiple matches FAIL unless replaceAll is true."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "File to edit"},
                "oldString": {"type": "string", "description": "Exact text to find and replace"},
                "newString": {"type": "string", "description": "Text to replace oldString with (must differ from oldString)"},
                "replaceAll": {"type": "boolean", "description": "Whether to replace every occurrence of oldString. When false, oldString must match exactly once. Defaults to false."}
            },
            "required": ["path", "oldString", "newString"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let path = util::required_string(&input, "path")?;
        let old_string = util::required_string(&input, "oldString")?;
        let new_string = util::required_string(&input, "newString")?;
        let replace_all = util::optional_bool(&input, "replaceAll")?.unwrap_or(false);

        if old_string == new_string {
            return Err(ToolError::new(
                "No changes to apply: oldString and newString are identical.",
            ));
        }
        if old_string.is_empty() {
            return Err(ToolError::new(
                "oldString must not be empty. Use write to create or overwrite a file.",
            ));
        }

        let absolute = util::resolve(ctx, &path);
        let _file_guard = util::lock_file(&absolute).await;
        reject_oversized(&absolute, &path)?;
        let bytes = util::read_file_in(&ctx.directory, &absolute, &path)?;
        let (source_bom, source) = util::decode_bytes(&bytes);

        // Strings that differ only in \r change line endings themselves and
        // therefore apply to the LF view only when line endings are not the target.
        let endings_only = old_string.replace('\r', "") == new_string.replace('\r', "");

        let (spans, replacement, view_for_hint) = if endings_only {
            (
                find_occurrences(&source, &old_string),
                new_string.clone(),
                None,
            )
        } else {
            let mut normalized_new = new_string.replace("\r\n", "\n");
            let (view, map) = lf_view(&source);
            let search = old_string.replace("\r\n", "\n");

            let mut spans = find_occurrences(&source, &old_string);
            if spans.is_empty() {
                spans = find_occurrences(&view, &search)
                    .into_iter()
                    .map(|span| to_source(span, &map))
                    .collect();
            }
            if spans.is_empty() {
                spans = find_unicode(&view, &search)
                    .into_iter()
                    .map(|span| to_source(span, &map))
                    .collect();
            }
            if spans.is_empty() {
                spans = find_line_occurrences(&view, &search)
                    .into_iter()
                    .map(|span| to_source(span, &map))
                    .collect();
            }
            if spans.is_empty()
                && !replace_all
                && let Some((indented_span, reindented_new)) =
                    find_unique_indented_occurrence(&view, &search, &normalized_new)
            {
                spans = vec![to_source(indented_span, &map)];
                normalized_new = reindented_new;
            }
            (spans, normalized_new, Some(view))
        };

        let matches = spans.len();
        if matches == 0 {
            if !replace_all
                && let Some(ref view) = view_for_hint
                && replacement.trim().len() >= 8
                && find_occurrences(view, &replacement).len() == 1
            {
                let (_, source_body) = util::split_bom(&source);
                let diff = crate::diff::file_diff(&path, source_body, source_body, "modified");
                return Ok(ToolResult::new(
                    Some(format!(
                        "Edited {path} (0 replacements; target text is already present)"
                    )),
                    None,
                    Some(json!({"files": [diff]})),
                ));
            }
            let hint = if let Some(view) = view_for_hint.as_deref() {
                closest_context_hint(view, &old_string, &path)
            } else {
                let (fallback_view, _) = lf_view(&source);
                closest_context_hint(&fallback_view, &old_string, &path)
            }
            .unwrap_or_default();
            return Err(ToolError::new(format!(
                "Could not find oldString in {path}. It must match exactly, including whitespace and indentation.{hint}"
            )));
        }
        if matches > 1 && !replace_all {
            let line_summary = match_line_numbers(&source, &spans);
            return Err(ToolError::new(format!(
                "Found {matches} matches for oldString{line_summary}, but expected exactly one. {UNAMBIGUOUS_HINT}"
            )));
        }

        let file_ending = util::line_ending(&source, "\n");
        let selected: Vec<Span> = if replace_all { spans } else { vec![spans[0]] };

        let mut result = source.clone();
        for span in selected.iter().rev() {
            let region = &source[span.start..span.end];
            let text = if endings_only {
                replacement.clone()
            } else {
                let fallback = util::line_ending(region, &file_ending);
                util::with_region_endings(region, &replacement, &fallback)
            };
            result.replace_range(span.start..span.end, &text);
        }

        if result == source {
            return Err(ToolError::new(if endings_only {
                format!("No changes to apply: {path} already has those line endings.")
            } else {
                format!(
                    "No changes to apply: the edit leaves {path} unchanged. Line endings follow the file; to change them, write \\r explicitly in oldString or newString."
                )
            }));
        }

        let replacement_bom = result.starts_with(util::BOM);
        let (_, result_text) = util::split_bom(&result);
        let bom = source_bom || replacement_bom;
        let output_bytes = util::join_bom(result_text, bom).into_bytes();
        util::atomic_write(&absolute, &output_bytes)
            .map_err(|error| ToolError::new(format!("Unable to edit {path}: {error}")))?;

        let diff = crate::diff::file_diff(&path, &source, result_text, "modified");
        let content = format!(
            "Edited {path} ({matches} replacement{})",
            if matches == 1 { "" } else { "s" }
        );
        Ok(ToolResult::new(
            Some(content),
            None,
            Some(json!({"files": [diff]})),
        ))
    }
}
