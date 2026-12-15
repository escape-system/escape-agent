//! `grep` tool: line-oriented content search with `grep-searcher`/`grep-regex`.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use async_trait::async_trait;
use grep_regex::RegexMatcherBuilder;
use grep_searcher::sinks::UTF8;
use grep_searcher::{BinaryDetection, Searcher, SearcherBuilder, Sink, SinkContext, SinkMatch};
use serde_json::{Value, json};

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};

pub const DEFAULT_LIMIT: usize = 100;
pub const MAX_CONTEXT_LINES: usize = 20;
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_LINE_CHARS: usize = 2_000;

#[derive(Debug, Default, Clone, Copy)]
pub struct GrepTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OutputMode {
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

struct Hit {
    path: String,
    line: u64,
    text: String,
    is_context: bool,
    break_before: bool,
}

struct FileCount {
    path: String,
    count: usize,
}

enum SearchError {
    InvalidPattern(String),
}

#[async_trait]
impl Tool for GrepTool {
    fn name(&self) -> &str {
        "grep"
    }

    fn description(&self) -> &str {
        "Search file contents using ripgrep's regular expression syntax or literal text matching. Prefer this (alongside `glob` and `code_map`) over running `rg`/`grep` in `shell`. Supports `path`, `include`/`exclude` globs, `output_mode` ('content' | 'files_with_matches' | 'count'), `context`/`before`/`after` lines, `offset`, and `limit`."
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
                "offset": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Number of matches (or matching files) to skip before returning results (default: 0)."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of matches (or matching files) to return (default: 100)"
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
        let search = util::optional_string(&input, "path")?;
        let include = util::optional_string(&input, "include")?;
        let exclude = util::optional_string(&input, "exclude")?;
        let mode_raw = util::optional_string(&input, "output_mode")?;
        let output_mode = OutputMode::parse(mode_raw.as_deref())?;
        let context = util::optional_u64(&input, "context")?
            .map_or(0, util::to_usize)
            .min(MAX_CONTEXT_LINES);
        let before = util::optional_u64(&input, "before")?
            .map_or(context, util::to_usize)
            .min(MAX_CONTEXT_LINES);
        let after = util::optional_u64(&input, "after")?
            .map_or(context, util::to_usize)
            .min(MAX_CONTEXT_LINES);
        let literal = util::optional_bool(&input, "literal")?.unwrap_or(false);
        let case_sensitive = util::optional_bool(&input, "caseSensitive")?.unwrap_or(true);
        let offset = util::optional_u64(&input, "offset")?.map_or(0, util::to_usize);
        let limit = util::optional_u64(&input, "limit")?
            .map_or(DEFAULT_LIMIT, util::to_usize)
            .max(1);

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
                offset,
                limit,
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
        };

        Ok(format_search_output(output_mode, output, offset))
    }
}

struct SearchOptions<'a> {
    pattern: &'a str,
    include: Option<&'a str>,
    exclude: Option<&'a str>,
    output_mode: OutputMode,
    before: usize,
    after: usize,
    literal: bool,
    case_sensitive: bool,
    offset: usize,
    limit: usize,
}

enum SearchOutcome {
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

fn format_search_output(mode: OutputMode, outcome: SearchOutcome, offset: usize) -> ToolResult {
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

struct ContextContentSink<'a> {
    display: &'a str,
    offset: usize,
    limit: usize,
    total_seen: &'a mut usize,
    kept_matches: &'a mut usize,
    truncated: &'a mut bool,
    hits: &'a mut Vec<Hit>,
    pending_before: Vec<(u64, String)>,
    need_break: bool,
}

impl Sink for ContextContentSink<'_> {
    type Error = io::Error;

    fn matched(&mut self, _searcher: &Searcher, mat: &SinkMatch<'_>) -> Result<bool, Self::Error> {
        let idx = *self.total_seen;
        if idx >= self.offset && *self.kept_matches >= self.limit {
            *self.truncated = true;
            return Ok(false);
        }
        *self.total_seen += 1;
        if idx < self.offset {
            self.pending_before.clear();
            return Ok(true);
        }
        *self.kept_matches += 1;
        let line_no = mat.line_number().unwrap_or(0);
        let text = clamp_line(String::from_utf8_lossy(mat.bytes()).trim_end_matches(['\n', '\r']));
        let mut break_flag = self.need_break && !self.hits.is_empty();
        self.need_break = false;
        for (ctx_line, ctx_text) in self.pending_before.drain(..) {
            self.hits.push(Hit {
                path: self.display.to_string(),
                line: ctx_line,
                text: ctx_text,
                is_context: true,
                break_before: std::mem::take(&mut break_flag),
            });
        }
        self.hits.push(Hit {
            path: self.display.to_string(),
            line: line_no,
            text,
            is_context: false,
            break_before: break_flag,
        });
        Ok(true)
    }

    fn context(
        &mut self,
        _searcher: &Searcher,
        ctx: &SinkContext<'_>,
    ) -> Result<bool, Self::Error> {
        let line_no = ctx.line_number().unwrap_or(0);
        let text = clamp_line(String::from_utf8_lossy(ctx.bytes()).trim_end_matches(['\n', '\r']));
        match ctx.kind() {
            grep_searcher::SinkContextKind::Before => {
                self.pending_before.push((line_no, text));
            }
            grep_searcher::SinkContextKind::After => {
                if *self.total_seen > self.offset && *self.kept_matches > 0 {
                    let break_flag = self.need_break && !self.hits.is_empty();
                    self.need_break = false;
                    self.hits.push(Hit {
                        path: self.display.to_string(),
                        line: line_no,
                        text,
                        is_context: true,
                        break_before: break_flag,
                    });
                }
            }
            grep_searcher::SinkContextKind::Other => {}
        }
        Ok(true)
    }

    fn context_break(&mut self, _searcher: &Searcher) -> Result<bool, Self::Error> {
        self.pending_before.clear();
        if *self.kept_matches > 0 {
            self.need_break = true;
        }
        Ok(true)
    }
}

fn search_in(
    root: &Path,
    is_file: bool,
    directory: &Path,
    options: &SearchOptions<'_>,
) -> Result<SearchOutcome, SearchError> {
    let matcher = RegexMatcherBuilder::new()
        .case_insensitive(!options.case_sensitive)
        .fixed_strings(options.literal)
        .build(options.pattern)
        .map_err(|error| SearchError::InvalidPattern(error.to_string()))?;
    let include = options
        .include
        .map(util::PathGlob::new)
        .transpose()
        .map_err(SearchError::InvalidPattern)?;
    let exclude = options
        .exclude
        .map(util::PathGlob::new)
        .transpose()
        .map_err(SearchError::InvalidPattern)?;

    let files = collect_files(root, is_file, include.as_ref(), exclude.as_ref());

    match options.output_mode {
        OutputMode::FilesWithMatches => Ok(search_files_mode(
            &matcher,
            &files,
            directory,
            options.offset,
            options.limit,
        )),
        OutputMode::Count => Ok(search_count_mode(
            &matcher,
            &files,
            directory,
            options.offset,
            options.limit,
        )),
        OutputMode::Content => Ok(search_content_mode(&matcher, &files, directory, options)),
    }
}

fn search_files_mode(
    matcher: &grep_regex::RegexMatcher,
    files: &[(PathBuf, String)],
    directory: &Path,
    offset: usize,
    limit: usize,
) -> SearchOutcome {
    let mut matched_files = Vec::new();
    let mut seen_files = 0usize;
    let mut truncated = false;
    for (path, _) in files {
        let mut found = false;
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .build();
        let _ = searcher.search_path(
            matcher,
            path,
            UTF8(|_, _| {
                found = true;
                Ok(false)
            }),
        );
        if found {
            if seen_files >= offset {
                if matched_files.len() >= limit {
                    truncated = true;
                    break;
                }
                matched_files.push(util::relative_display(directory, path));
            }
            seen_files += 1;
        }
    }
    SearchOutcome::Files {
        files: matched_files,
        truncated,
    }
}

fn search_count_mode(
    matcher: &grep_regex::RegexMatcher,
    files: &[(PathBuf, String)],
    directory: &Path,
    offset: usize,
    limit: usize,
) -> SearchOutcome {
    let mut counts = Vec::new();
    let mut total_matches = 0usize;
    let mut seen_files = 0usize;
    let mut truncated = false;
    for (path, _) in files {
        let mut count = 0usize;
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .build();
        let _ = searcher.search_path(
            matcher,
            path,
            UTF8(|_, _| {
                count += 1;
                Ok(true)
            }),
        );
        if count > 0 {
            if seen_files >= offset {
                if counts.len() >= limit {
                    truncated = true;
                    break;
                }
                total_matches += count;
                counts.push(FileCount {
                    path: util::relative_display(directory, path),
                    count,
                });
            }
            seen_files += 1;
        }
    }
    SearchOutcome::Counts {
        files: counts,
        total_matches,
        truncated,
    }
}

fn search_content_mode(
    matcher: &grep_regex::RegexMatcher,
    files: &[(PathBuf, String)],
    directory: &Path,
    options: &SearchOptions<'_>,
) -> SearchOutcome {
    let mut hits = Vec::new();
    let mut total_seen = 0usize;
    let mut kept_matches = 0usize;
    let mut truncated = false;
    for (path, _) in files {
        if truncated {
            break;
        }
        let display = util::relative_display(directory, path);
        let mut searcher = SearcherBuilder::new()
            .binary_detection(BinaryDetection::quit(b'\x00'))
            .line_number(true)
            .before_context(options.before)
            .after_context(options.after)
            .build();
        let mut sink = ContextContentSink {
            display: &display,
            offset: options.offset,
            limit: options.limit,
            total_seen: &mut total_seen,
            kept_matches: &mut kept_matches,
            truncated: &mut truncated,
            hits: &mut hits,
            pending_before: Vec::new(),
            need_break: false,
        };
        let _ = searcher.search_path(matcher, path, &mut sink);
    }
    SearchOutcome::Content {
        hits,
        match_count: kept_matches,
        truncated,
    }
}

fn collect_files(
    root: &Path,
    is_file: bool,
    include: Option<&util::PathGlob>,
    exclude: Option<&util::PathGlob>,
) -> Vec<(PathBuf, String)> {
    if is_file {
        if crate::sandbox::is_protected_secret_path(root) {
            return Vec::new();
        }
        let relative = util::slash(root.file_name().map_or(root, Path::new));
        if include.is_some_and(|inc| !inc.is_match(&relative))
            || exclude.is_some_and(|exc| exc.is_match(&relative))
        {
            return Vec::new();
        }
        return vec![(root.to_path_buf(), relative)];
    }
    let mut builder = ignore::WalkBuilder::new(root);
    builder
        .standard_filters(true)
        .hidden(false)
        .follow_links(false)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"));
    let mut files = Vec::new();
    for entry in builder.build() {
        let Ok(entry) = entry else { continue };
        if !entry.file_type().is_some_and(|kind| kind.is_file()) {
            continue;
        }
        if crate::sandbox::is_protected_secret_path(entry.path()) {
            continue;
        }
        let relative = util::slash(entry.path().strip_prefix(root).unwrap_or(entry.path()));
        if include.is_some_and(|inc| !inc.is_match(&relative)) {
            continue;
        }
        if exclude.is_some_and(|exc| exc.is_match(&relative)) {
            continue;
        }
        files.push((entry.path().to_path_buf(), relative));
    }
    files.sort_by(|left, right| left.1.cmp(&right.1));
    files
}

fn clamp_line(line: &str) -> String {
    if line.chars().count() > MAX_LINE_CHARS {
        let head: String = line.chars().take(MAX_LINE_CHARS).collect();
        format!("{head}...")
    } else {
        line.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            session_id: "ses_grep".to_string(),
            directory: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            cancel: None,
            whole_read: false,
        }
    }

    #[tokio::test]
    async fn skips_binary_files_with_nul_bytes() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("binary.bin"), b"\x00needle\n").unwrap();
        fs::write(dir.path().join("text.rs"), "let needle = 1;\n").unwrap();

        let result = GrepTool
            .execute(&ctx(dir.path()), json!({"pattern": "needle"}))
            .await
            .expect("grep should succeed");
        let output = result.output.expect("text output");
        assert!(output.contains("text.rs"), "{output}");
        assert!(!output.contains("binary.bin"), "{output}");
    }

    #[tokio::test]
    async fn grep_skips_protected_secret_files_and_direct_file_target() {
        let dir = TempDir::new().unwrap();
        let acp_path = dir.path().join("acp-profiles.json");
        fs::write(&acp_path, "{\"token\":\"SECRET_NEEDLE\"}\n").unwrap();
        fs::write(
            dir.path().join("antigravity-oauth-token.json"),
            "\"SECRET_NEEDLE\"\n",
        )
        .unwrap();
        fs::write(dir.path().join("clean.rs"), "// SECRET_NEEDLE\n").unwrap();

        let dir_result = GrepTool
            .execute(&ctx(dir.path()), json!({"pattern": "SECRET_NEEDLE"}))
            .await
            .expect("directory grep should succeed");
        let dir_output = dir_result.output.expect("text output");
        assert!(dir_output.contains("clean.rs"), "{dir_output}");
        assert!(!dir_output.contains("acp-profiles.json"), "{dir_output}");
        assert!(
            !dir_output.contains("antigravity-oauth-token.json"),
            "{dir_output}"
        );

        let direct_result = GrepTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "SECRET_NEEDLE",
                    "path": acp_path.to_string_lossy(),
                }),
            )
            .await
            .expect("direct file grep should not error");
        let direct_output = direct_result.output.expect("text output");
        assert_eq!(direct_output, "No matches found");
        assert_eq!(direct_result.metadata.expect("meta")["matches"], json!(0));
    }

    #[tokio::test]
    async fn grep_supports_modes_context_exclude_offset_and_missing_hints() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("alpha.rs"),
            "top\nfn target_one() {\n    body\n}\n",
        )
        .unwrap();
        fs::write(
            dir.path().join("beta.rs"),
            "fn target_one() {}\nfn target_two() {}\n",
        )
        .unwrap();
        fs::write(dir.path().join("alpha.test.rs"), "fn target_one() {}\n").unwrap();

        let files_mode = GrepTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "target_one",
                    "output_mode": "files_with_matches",
                    "exclude": "*.test.rs"
                }),
            )
            .await
            .unwrap();
        let files_out = files_mode.output.unwrap();
        assert!(files_out.contains("alpha.rs"), "{files_out}");
        assert!(files_out.contains("beta.rs"), "{files_out}");
        assert!(!files_out.contains("alpha.test.rs"), "{files_out}");

        let count_mode = GrepTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "target_",
                    "output_mode": "count",
                    "exclude": "*.test.rs"
                }),
            )
            .await
            .unwrap();
        let count_out = count_mode.output.unwrap();
        assert!(count_out.contains("alpha.rs: 1"), "{count_out}");
        assert!(count_out.contains("beta.rs: 2"), "{count_out}");

        let ctx_mode = GrepTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "target_one",
                    "path": "alpha.rs",
                    "before": 1,
                    "after": 1
                }),
            )
            .await
            .unwrap();
        let ctx_out = ctx_mode.output.unwrap();
        assert!(ctx_out.contains("Line 1- top"), "{ctx_out}");
        assert!(ctx_out.contains("Line 2: fn target_one()"), "{ctx_out}");
        assert!(ctx_out.contains("Line 3-     body"), "{ctx_out}");

        let paged = GrepTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "target_",
                    "path": "beta.rs",
                    "offset": 1,
                    "limit": 1
                }),
            )
            .await
            .unwrap();
        let paged_out = paged.output.unwrap();
        assert!(paged_out.contains("target_two"), "{paged_out}");
        assert!(!paged_out.contains("target_one"), "{paged_out}");

        let miss = GrepTool
            .execute(
                &ctx(dir.path()),
                json!({"pattern": "target", "path": "alph.rs"}),
            )
            .await
            .unwrap_err();
        assert!(miss.message.contains("alpha.rs"), "{}", miss.message);
    }
}
