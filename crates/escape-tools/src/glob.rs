//! `glob` tool: ripgrep `--files` semantics via the `ignore` crate.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use async_trait::async_trait;
use serde_json::{Value, json};

use crate::util;
use crate::{Tool, ToolContext, ToolError, ToolResult};

pub const DEFAULT_LIMIT: usize = 100;
pub const SEARCH_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Default, Clone, Copy)]
pub struct GlobTool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GlobSortBy {
    Path,
    Mtime,
}

impl GlobSortBy {
    fn parse(raw: Option<&str>) -> Result<Self, ToolError> {
        match raw {
            None | Some("path") => Ok(Self::Path),
            Some("mtime") => Ok(Self::Mtime),
            Some(other) => Err(ToolError::new(format!(
                "Invalid arguments: unsupported `sort_by` '{other}' (expected 'path' or 'mtime')"
            ))),
        }
    }
}

#[async_trait]
impl Tool for GlobTool {
    fn name(&self) -> &str {
        "glob"
    }

    fn description(&self) -> &str {
        "Search file and directory paths using a glob pattern (examples: \"**/*.ts\", \"src/**/*.tsx\"). Prefer over running `find` or `ls` in `shell`. Supports `exclude`, `max_depth`, `include_dirs`, `sort_by` ('path' | 'mtime'), and `limit`."
    }

    fn schema(&self) -> Value {
        json!({
            "type": "object",
            "properties": {
                "pattern": {
                    "type": "string",
                    "description": "Glob pattern to match files against"
                },
                "path": {
                    "type": "string",
                    "description": "Directory to search. Defaults to the current working directory."
                },
                "exclude": {
                    "type": "string",
                    "description": "Glob pattern to exclude matching files or paths."
                },
                "hidden": {
                    "type": "boolean",
                    "description": "Include hidden files and directories (defaults to server config `tools.search.include_hidden`, which is `true`)."
                },
                "no_ignore": {
                    "type": "boolean",
                    "description": "Include gitignored paths such as node_modules or build artifacts (defaults to server config `tools.search.include_gitignored`, which is `true`; pass `false` to respect `.gitignore`)."
                },
                "include_dirs": {
                    "type": "boolean",
                    "description": "Include matching directories (suffixed with `/`, default: false)."
                },
                "max_depth": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum directory depth to traverse from `path` (e.g. 1 lists immediate entries)."
                },
                "sort_by": {
                    "type": "string",
                    "enum": ["path", "mtime"],
                    "description": "Sort results alphabetically by 'path' (default) or newest modified first ('mtime')."
                },
                "limit": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Maximum number of matching files to return (default: 100)"
                }
            },
            "required": ["pattern"],
            "additionalProperties": false
        })
    }

    async fn execute(&self, ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
        let pattern = util::required_string(&input, "pattern")?;
        let search = util::optional_string(&input, "path")?;
        let exclude = util::optional_string(&input, "exclude")?;
        let hidden = util::optional_bool(&input, "hidden")?
            .unwrap_or_else(crate::search_defaults::include_hidden);
        let no_ignore = util::optional_bool(&input, "no_ignore")?
            .unwrap_or_else(crate::search_defaults::include_gitignored);
        let include_dirs = util::optional_bool(&input, "include_dirs")?.unwrap_or(false);
        let max_depth = util::optional_u64(&input, "max_depth")?.map(|d| util::to_usize(d.max(1)));
        let sort_by = GlobSortBy::parse(util::optional_string(&input, "sort_by")?.as_deref())?;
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
        if !metadata.is_dir() {
            return Err(ToolError::new(format!(
                "Search path is not a directory: {display}"
            )));
        }

        util::PathGlob::new(&pattern)
            .map_err(|error| ToolError::new(format!("Invalid glob pattern: {error}")))?;
        if let Some(exc) = exclude.as_deref() {
            util::PathGlob::new(exc).map_err(|error| {
                ToolError::new(format!("Invalid exclude glob pattern: {error}"))
            })?;
        }

        let directory = ctx.directory.clone();
        let root_for_task = root.clone();
        let pattern_for_task = pattern.clone();
        let task = tokio::task::spawn_blocking(move || {
            walk(&WalkOptions {
                root: &root_for_task,
                directory: &directory,
                pattern: &pattern_for_task,
                exclude: exclude.as_deref(),
                hidden,
                no_ignore,
                include_dirs,
                max_depth,
                sort_by,
                limit,
            })
        });

        let result = tokio::time::timeout(SEARCH_TIMEOUT, task)
            .await
            .map_err(|_| {
                ToolError::new(format!(
                    "Search timed out after {} seconds. Consider using a more specific path or pattern.",
                    SEARCH_TIMEOUT.as_secs()
                ))
            })?
            .map_err(|error| ToolError::new(format!("Unable to find files matching {pattern}: {error}")))?
            .map_err(|error| ToolError::new(format!("Unable to find files matching {pattern}: {error}")))?;

        let (entries, total, truncated) = result;
        let count = entries.len();
        let mut lines = if entries.is_empty() {
            vec!["No files found".to_string()]
        } else {
            entries
        };
        if truncated {
            lines.push(String::new());
            lines.push(format!(
                "(Results are truncated: showing first {count} of {total} matches. Consider using a more specific path, `max_depth`, or `exclude`.)"
            ));
        }

        Ok(ToolResult::new(
            Some(lines.join("\n")),
            None,
            Some(json!({"count": count, "total": total, "truncated": truncated})),
        ))
    }
}

struct WalkOptions<'a> {
    root: &'a Path,
    directory: &'a Path,
    pattern: &'a str,
    exclude: Option<&'a str>,
    hidden: bool,
    no_ignore: bool,
    include_dirs: bool,
    max_depth: Option<usize>,
    sort_by: GlobSortBy,
    limit: usize,
}

fn walk(opts: &WalkOptions<'_>) -> Result<(Vec<String>, usize, bool), String> {
    let matcher = util::PathGlob::new(opts.pattern)?;
    let exclude = opts.exclude.map(util::PathGlob::new).transpose()?;
    let mut builder = ignore::WalkBuilder::new(opts.root);
    builder
        .standard_filters(!opts.no_ignore)
        .hidden(!opts.hidden)
        .follow_links(false)
        .max_depth(opts.max_depth)
        .filter_entry(|entry| entry.file_name() != std::ffi::OsStr::new(".git"));

    let mut entries: Vec<(SystemTime, String)> = Vec::new();
    for entry in builder.build() {
        let Ok(entry) = entry else { continue };
        let is_file = entry.file_type().is_some_and(|kind| kind.is_file());
        let is_dir = opts.include_dirs && entry.file_type().is_some_and(|kind| kind.is_dir());
        if !is_file && !is_dir {
            continue;
        }
        let path = entry.path();
        let relative_to_root = path.strip_prefix(opts.root).unwrap_or(path);
        let relative = util::slash(relative_to_root);
        if relative.is_empty() {
            continue;
        }
        if crate::sandbox::is_protected_secret_path(path) {
            continue;
        }
        if !matcher.is_match(&relative)
            || exclude.as_ref().is_some_and(|exc| exc.is_match(&relative))
        {
            continue;
        }
        let mut display = util::relative_display(opts.directory, path);
        if is_dir && !display.ends_with('/') {
            display.push('/');
        }
        let mtime = if opts.sort_by == GlobSortBy::Mtime {
            entry
                .metadata()
                .ok()
                .and_then(|meta| meta.modified().ok())
                .unwrap_or(SystemTime::UNIX_EPOCH)
        } else {
            SystemTime::UNIX_EPOCH
        };
        entries.push((mtime, display));
    }
    match opts.sort_by {
        GlobSortBy::Path => entries.sort_by(|a, b| a.1.cmp(&b.1)),
        GlobSortBy::Mtime => entries.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1))),
    }
    let total = entries.len();
    let truncated = total > opts.limit;
    entries.truncate(opts.limit);
    let paths = entries.into_iter().map(|(_, p)| p).collect();
    Ok((paths, total, truncated))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            session_id: "ses_glob".to_string(),
            directory: dir.to_path_buf(),
            cwd: dir.to_path_buf(),
            cancel: None,
            whole_read: false,
        }
    }

    #[tokio::test]
    async fn glob_truncation_sorts_before_applying_limit() {
        let dir = TempDir::new().unwrap();
        for name in ["z.rs", "m.rs", "a.rs", "b.rs"] {
            fs::write(dir.path().join(name), "").unwrap();
        }
        let result = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*.rs", "limit": 2}))
            .await
            .expect("glob should succeed");
        let output = result.output.expect("text output");
        assert!(output.starts_with("a.rs\nb.rs"), "{output}");
        assert!(!output.contains("z.rs"), "{output}");
        assert_eq!(result.metadata.unwrap()["truncated"], true);
    }

    #[tokio::test]
    async fn glob_skips_protected_secret_files() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("clean.json"), "{}").unwrap();
        fs::write(dir.path().join("acp-profiles.json"), "{}").unwrap();
        fs::write(dir.path().join("antigravity-oauth-token.json"), "{}").unwrap();

        let result = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*.json"}))
            .await
            .expect("glob should succeed");
        let output = result.output.expect("text output");
        assert!(output.contains("clean.json"), "{output}");
        assert!(!output.contains("acp-profiles.json"), "{output}");
        assert!(!output.contains("antigravity-oauth-token.json"), "{output}");
    }

    #[tokio::test]
    async fn glob_supports_exclude_max_depth_dirs_mtime_and_total() {
        let dir = TempDir::new().unwrap();
        let sub = dir.path().join("nested");
        fs::create_dir(&sub).unwrap();
        fs::write(dir.path().join("top.rs"), "").unwrap();
        fs::write(dir.path().join("top.test.rs"), "").unwrap();
        fs::write(sub.join("deep.rs"), "").unwrap();

        let shallow = GlobTool
            .execute(
                &ctx(dir.path()),
                json!({
                    "pattern": "*",
                    "max_depth": 1,
                    "include_dirs": true,
                    "exclude": "*.test.rs"
                }),
            )
            .await
            .unwrap();
        let out = shallow.output.unwrap();
        assert!(out.contains("nested/"), "{out}");
        assert!(out.contains("top.rs"), "{out}");
        assert!(!out.contains("deep.rs"), "{out}");
        assert!(!out.contains("top.test.rs"), "{out}");

        let limited = GlobTool
            .execute(
                &ctx(dir.path()),
                json!({"pattern": "*.rs", "sort_by": "mtime", "limit": 1}),
            )
            .await
            .unwrap();
        let lim_meta = limited.metadata.unwrap();
        assert_eq!(lim_meta["count"], 1);
        assert_eq!(lim_meta["total"], 3);
        assert_eq!(lim_meta["truncated"], true);

        let err = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*", "path": "neste"}))
            .await
            .unwrap_err();
        assert!(err.message.contains("nested/"), "{}", err.message);
    }

    #[tokio::test]
    async fn glob_includes_gitignore_by_default_and_filters_when_no_ignore_is_false() {
        let dir = TempDir::new().unwrap();
        fs::create_dir(dir.path().join(".git")).unwrap();
        fs::write(dir.path().join(".gitignore"), "node_modules/\n").unwrap();
        fs::create_dir_all(dir.path().join("node_modules/pkg")).unwrap();
        fs::write(dir.path().join("node_modules/pkg/index.js"), "").unwrap();
        fs::write(dir.path().join("main.js"), "").unwrap();

        let default_res = GlobTool
            .execute(&ctx(dir.path()), json!({"pattern": "*.js"}))
            .await
            .expect("default glob succeeds");
        let default_out = default_res.output.unwrap();
        assert!(default_out.contains("main.js"), "{default_out}");
        assert!(
            default_out.contains("node_modules/pkg/index.js"),
            "{default_out}"
        );

        let filtered_res = GlobTool
            .execute(
                &ctx(dir.path()),
                json!({"pattern": "*.js", "no_ignore": false}),
            )
            .await
            .expect("filtered glob succeeds");
        let filtered_out = filtered_res.output.unwrap();
        assert!(filtered_out.contains("main.js"), "{filtered_out}");
        assert!(!filtered_out.contains("node_modules"), "{filtered_out}");
    }
}
