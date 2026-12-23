//! `grep` tool: line-oriented content search with `grep-searcher`/`grep-regex`.

mod format;
mod search;
#[cfg(test)]
mod tests;

use std::fs;
use std::time::Duration;

use async_trait::async_trait;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};
use format::format_search_output;
use search::search_in;

pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_CONTEXT_LINES: usize = 20;
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LINE_CHARS: usize = 2_000;

#[derive(Debug, Default, Clone, Copy)]
pub struct GrepTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum OutputMode {
    Content,
    FilesWithMatches,
    Count,
}

impl OutputMode {
    fn parse(raw: Option<&str>) -> Result<Self, ToolError> {
        match raw {
            None | Some("content") => Ok(Self::Content),
            Some("files_with_matches") => Ok(Self::FilesWithMatches),
            Some("count") => Ok(Self::Count),
            Some(other) => Err(ToolError::new(format!(
                "Invalid arguments: unsupported `output_mode` '{other}' (expected 'content', 'files_with_matches', or 'count')"
            ))),
        }
    }
}

pub(super) struct Hit {
    pub(super) path: String,
    pub(super) line: u64,
    pub(super) text: String,
    pub(super) is_context: bool,
    pub(super) break_before: bool,
}

pub(super) struct FileCount {
    pub(super) path: String,
    pub(super) count: usize,
}

pub(super) enum SearchError {
    InvalidPattern(String),
    Cancelled,
}

#[allow(clippy::struct_excessive_bools)]
pub(super) struct SearchOptions<'a> {
    pub(super) pattern: &'a str,
    pub(super) include: Option<&'a str>,
    pub(super) exclude: Option<&'a str>,
    pub(super) output_mode: OutputMode,
    pub(super) before: usize,
    pub(super) after: usize,
    pub(super) literal: bool,
    pub(super) case_sensitive: bool,
    pub(super) hidden: bool,
    pub(super) no_ignore: bool,
    pub(super) max_filesize: Option<u64>,
    pub(super) offset: usize,
    pub(super) limit: usize,
    pub(super) cancel: Option<&'a CancellationToken>,
}

pub(super) enum SearchOutcome {
    Content {
        hits: Vec<Hit>,
        match_count: usize,
        truncated: bool,
    },
    Files {
        files: Vec<String>,
        truncated: bool,
    },
    Counts {
        files: Vec<FileCount>,
        total_matches: usize,
        truncated: bool,
    },
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents using ripgrep's regular expression syntax or literal text matching. Prefer this (alongside `glob` and `code_intel`) over running `rg`/`grep` in `shell`. Supports `path`, `include`/`exclude` globs, `output_mode` ('content' | 'files_with_matches' | 'count'), `context`/`before`/`after` lines, `offset`, and `limit`."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Regular expression or literal text to match in file contents."
                },
                "path": {
                    "type": "string",
                    "description": "File or directory to search. Defaults to the current working directory."
                },
                "include": {
                    "type": "string",
                    "description": "Glob pattern to filter included files (for example, \"*.js\" or \"*.{ts,tsx}\")"
                },
                "exclude": {
                    "type": "string",
                    "description": "Glob pattern to exclude files or paths (for example, \"*.test.js\" or \"fixtures/**\")"
                },
                "output_mode": {
                    "type": "string",
                    "enum": ["content", "files_with_matches", "count"],
                    "description": "Output mode: 'content' shows matching lines (default), 'files_with_matches' lists only file paths, 'count' shows match counts per file."
                },
                "context": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of context lines to include before and after each match in 'content' mode (max 20)."
                },
                "before": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of context lines before each match in 'content' mode (overrides `context`, max 20)."
                },
                "after": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of context lines after each match in 'content' mode (overrides `context`, max 20)."
                },
                "literal": {
                    "type": "boolean",
                    "description": "Treat `pattern` as exact text instead of a regular expression (default: false)."
                },
                "caseSensitive": {
                    "type": "boolean",
                    "description": "Use case-sensitive matching (default: true)."
                },
                "hidden": {
                    "type": "boolean",
                    "description": "Include hidden files and directories (defaults to server config `tools.search.include_hidden`, which is `true`)."
                },
                "no_ignore": {
                    "type": "boolean",
                    "description": "Include gitignored paths such as node_modules or build artifacts (defaults to server config `tools.search.include_gitignored`, which is `true`; pass `false` to respect `.gitignore`)."
                },
                "max_filesize": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Optional maximum file size in bytes; files larger than this limit are skipped (0 or omitted means no limit)."
                },
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of matches (or matching files) to skip before returning results (default: 0)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Maximum number of matches (or matching files) to return (0 or omitted uses default 100)"
                }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    #[allow(clippy::too_many_lines)]
    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let pattern = util::required_string(&input, "pattern")?;
        if pattern.is_empty() {
            return Err(ToolError::new("Pattern must not be empty"));
        }
        let search = util::optional_nonempty_string(&input, "path")?.map(str::to_owned);
        let include = util::optional_nonempty_string(&input, "include")?.map(str::to_owned);
        let exclude = util::optional_nonempty_string(&input, "exclude")?.map(str::to_owned);
        let output_mode =
            OutputMode::parse(util::optional_nonempty_string(&input, "output_mode")?)?;
        let context = util::optional_u64(&input, "context")?
            .map_or(0, util::to_usize)
            .min(MAX_CONTEXT_LINES);
        let before = util::optional_u64(&input, "before")?
            .filter(|v| *v > 0)
            .map_or(context, util::to_usize)
            .min(MAX_CONTEXT_LINES);
        let after = util::optional_u64(&input, "after")?
            .filter(|v| *v > 0)
            .map_or(context, util::to_usize)
            .min(MAX_CONTEXT_LINES);
        let literal = util::optional_bool(&input, "literal")?.unwrap_or(false);
        let case_sensitive = util::optional_bool(&input, "caseSensitive")?.unwrap_or(true);
        let hidden = util::optional_bool(&input, "hidden")?
            .unwrap_or_else(crate::search_defaults::include_hidden);
        let no_ignore = util::optional_bool(&input, "no_ignore")?
            .unwrap_or_else(crate::search_defaults::include_gitignored);
        let max_filesize = util::optional_u64(&input, "max_filesize")?.filter(|bytes| *bytes > 0);
        let offset = util::optional_u64(&input, "offset")?.map_or(0, util::to_usize);
        let limit = util::optional_u64(&input, "limit")?
            .filter(|v| *v > 0)
            .map_or(DEFAULT_LIMIT, util::to_usize);

        if ctx
            .cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(ToolError::new("Tool execution cancelled"));
        }

        let display = search.clone().unwrap_or_else(|| ".".to_string());
        let root = util::resolve(ctx, search.as_deref().unwrap_or("."));
        let metadata = fs::metadata(&root).map_err(|_| {
            ToolError::new(util::missing_path_message(
                Some(&ctx.directory),
                &root,
                &display,
                "Search path does not exist",
            ))
        })?;
        let is_file = metadata.is_file();

        let directory = ctx.directory.clone();
        let pattern_for_task = pattern.clone();
        let cancel = ctx.cancel.clone();
        let task = tokio::task::spawn_blocking(move || {
            let options = SearchOptions {
                pattern: &pattern_for_task,
                include: include.as_deref(),
                exclude: exclude.as_deref(),
                output_mode,
                before,
                after,
                literal,
                case_sensitive,
                hidden,
                no_ignore,
                max_filesize,
                offset,
                limit,
                cancel: cancel.as_ref(),
            };
            search_in(&root, is_file, &directory, &options)
        });

        let result = tokio::time::timeout(SEARCH_TIMEOUT, task)
            .await
            .map_err(|_| {
                ToolError::new(format!(
                    "Search timed out after {} seconds. Consider using a more specific path or pattern.",
                    SEARCH_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|error| ToolError::new(format!("Unable to grep for {pattern}: {error}")))?;

        let output = match result {
            Ok(value) => value,
            Err(SearchError::InvalidPattern(message)) => {
                return Err(ToolError::new(format!("Invalid regex pattern: {message}")));
            }
            Err(SearchError::Cancelled) => {
                return Err(ToolError::new("Tool execution cancelled"));
            }
        };

        Ok(format_search_output(output_mode, output, offset))
    }
}
