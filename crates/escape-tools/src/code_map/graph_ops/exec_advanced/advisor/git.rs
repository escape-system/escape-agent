use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use serde_json::json;
use tokio::process::Command;

use super::super::super::super::CodeMapTool;
use super::super::super::super::native_index::{relative_scope, tree_root_for};
use super::super::super::super::ripwire::trimmed_stderr;
use super::super::super::exec_batch::truncate_budget;
use super::xml::xml_escape;
use crate::{ToolContext, ToolError, ToolResult};

const GIT_TIMEOUT_SECS: u64 = 15;

impl CodeMapTool {
    /// Safe read-only `git` inspection (`status`, `log`, `diff`, `show`, `branch`) without shell pipes.
    pub(in crate::code_map) async fn execute_git(
        ctx: &ToolContext,
        target_path: &Path,
        query: Option<&str>,
        limit: usize,
        max_tokens: usize,
    ) -> Result<ToolResult, ToolError> {
        let root = tree_root_for(ctx, target_path);
        let scope = relative_scope(&root, target_path);
        let parsed = parse_git_query(query.unwrap_or("status"), limit, scope.as_deref())?;

        let mut cmd = Command::new("git");
        crate::code_map::files::harden_git_tokio_command(&mut cmd);
        cmd.arg("--no-pager")
            .arg("-C")
            .arg(&root)
            .args(&parsed.args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);

        let cancel = ctx.cancel.clone().unwrap_or_default();
        let output = tokio::select! {
            () = cancel.cancelled() => return Err(ToolError::new("Tool execution cancelled")),
            res = tokio::time::timeout(Duration::from_secs(GIT_TIMEOUT_SECS), cmd.output()) => {
                match res {
                    Ok(Ok(out)) => out,
                    Ok(Err(err)) => {
                        return Err(ToolError::new(format!("Failed to execute git: {err}")));
                    }
                    Err(_) => {
                        return Err(ToolError::new(format!(
                            "git {} timed out after {GIT_TIMEOUT_SECS}s",
                            parsed.subcommand
                        )));
                    }
                }
            }
        };

        if !output.status.success() {
            let stderr = trimmed_stderr(&output.stderr).unwrap_or_else(|| "git failed".to_owned());
            return Err(ToolError::new(format!(
                "code_intel(operation=\"git\", query=\"{}\") failed: {stderr}",
                query.unwrap_or("status").trim()
            )));
        }

        let max_chars = max_tokens.saturating_mul(4).max(800);
        let stdout = String::from_utf8_lossy(&output.stdout);
        let trimmed = stdout.trim();
        let body = if trimmed.is_empty() {
            format!("(clean / no output for git {})", parsed.subcommand)
        } else {
            truncate_budget(trimmed, max_chars)
        };
        let header = format!(
            "<git subcommand=\"{}\" root=\"{}\">\n{body}\n</git>",
            parsed.subcommand,
            xml_escape(&root.display().to_string()),
        );
        Ok(ToolResult::text(header).with_metadata(json!({
            "operation": "git",
            "subcommand": parsed.subcommand,
            "engine": "git",
            "clean": trimmed.is_empty(),
        })))
    }
}

struct ParsedGit {
    subcommand: &'static str,
    args: Vec<String>,
}

fn parse_git_query(raw: &str, limit: usize, scope: Option<&str>) -> Result<ParsedGit, ToolError> {
    let trimmed = raw.trim();
    let trimmed = if trimmed.is_empty() {
        "status"
    } else {
        trimmed
    };
    let trimmed = trimmed.strip_prefix("git ").unwrap_or(trimmed).trim();

    if trimmed.contains('\0')
        || trimmed.contains(';')
        || trimmed.contains('&')
        || trimmed.contains('|')
        || trimmed.contains('`')
        || trimmed.contains("$(")
    {
        return Err(ToolError::new(
            "Unsupported characters in `git` query; pass a simple mode like 'status', 'log', 'log:20', 'diff', 'diff:main', 'show:HEAD', or 'branch'.",
        ));
    }

    let (verb, rest) = if let Some((left, right)) = trimmed.split_once(':') {
        (left.trim(), Some(right.trim()))
    } else if let Some((left, right)) = trimmed.split_once(char::is_whitespace) {
        (left.trim(), Some(right.trim()))
    } else {
        (trimmed, None)
    };

    let (rest_ref, pathspecs) = split_rev_and_pathspecs(rest)?;

    let (subcommand, mut args): (&'static str, Vec<String>) = match verb {
        "status" => (
            "status",
            vec![
                "status".to_owned(),
                "--short".to_owned(),
                "--branch".to_owned(),
            ],
        ),
        "log" => {
            let count = parse_log_count(rest_ref.as_deref(), limit);
            (
                "log",
                vec![
                    "log".to_owned(),
                    "--oneline".to_owned(),
                    "--decorate".to_owned(),
                    "-n".to_owned(),
                    count.to_string(),
                ],
            )
        }
        "diff" => {
            let mut v = vec!["diff".to_owned(), "--stat".to_owned()];
            if let Some(rev) = rest_ref.as_deref().filter(|s| !s.is_empty()) {
                if rev == "--patch" || rev == "patch" {
                    v = vec!["diff".to_owned()];
                } else {
                    push_rev_tokens(&mut v, rev)?;
                }
            }
            ("diff", v)
        }
        "show" => {
            // `rest_ref` may carry several whitespace-separated tokens (for example
            // `5a7fefdc --stat`); each one is validated and passed as its own argv entry.
            let mut v = vec!["show".to_owned(), "--stat".to_owned()];
            if let Some(rev) = rest_ref.as_deref().filter(|s| !s.is_empty()) {
                push_rev_tokens(&mut v, rev)?;
            }
            if !v.iter().skip(1).any(|a| !a.starts_with('-')) {
                v.push("HEAD".to_owned());
            }
            ("show", v)
        }
        "branch" => ("branch", vec!["branch".to_owned(), "-vv".to_owned()]),
        other => {
            return Err(ToolError::new(format!(
                "Unsupported read-only git query '{other}'. Expected 'status', 'log' (or 'log:20'), 'diff' (or 'diff:<ref>' / 'diff:patch' / 'diff -- <path>'), 'show:<rev>', or 'branch'."
            )));
        }
    };

    if !pathspecs.is_empty() {
        args.push("--".to_owned());
        args.extend(pathspecs);
    } else if let Some(rel) = scope.filter(|s| !s.is_empty()) {
        args.push("--".to_owned());
        args.push(rel.to_owned());
    }

    Ok(ParsedGit { subcommand, args })
}

fn split_rev_and_pathspecs(rest: Option<&str>) -> Result<(Option<String>, Vec<String>), ToolError> {
    let Some(raw) = rest.map(str::trim).filter(|s| !s.is_empty()) else {
        return Ok((None, Vec::new()));
    };
    let tokens: Vec<&str> = raw.split_whitespace().collect();
    let Some(sep_idx) = tokens.iter().position(|tok| *tok == "--") else {
        return Ok((Some(raw.to_owned()), Vec::new()));
    };
    let rev = if sep_idx == 0 {
        None
    } else {
        Some(tokens[..sep_idx].join(" "))
    };
    let mut pathspecs = Vec::new();
    for path in &tokens[sep_idx + 1..] {
        validate_git_pathspec(path)?;
        pathspecs.push((*path).to_owned());
    }
    Ok((rev, pathspecs))
}

fn validate_git_pathspec(value: &str) -> Result<(), ToolError> {
    if value.is_empty() || value.starts_with('-') {
        return Err(ToolError::new(format!(
            "Unsupported git option '{value}' in read-only git inspection."
        )));
    }
    Ok(())
}

fn parse_log_count(rest: Option<&str>, default_limit: usize) -> usize {
    let default = default_limit.clamp(1, 200);
    let Some(raw) = rest.filter(|s| !s.is_empty()) else {
        return default;
    };
    let stripped = raw.trim().strip_prefix("-n").map_or(raw.trim(), str::trim);
    stripped
        .strip_prefix('-')
        .unwrap_or(stripped)
        .parse::<usize>()
        .map_or(default, |n| n.clamp(1, 200))
}

/// Output-shaping flags that are safe to forward to read-only `git diff` / `git show`.
const SAFE_GIT_FLAGS: &[&str] = &[
    "--stat",
    "--patch",
    "--name-only",
    "--name-status",
    "--shortstat",
];

/// Append whitespace-separated revisions and safe output flags to `args`.
fn push_rev_tokens(args: &mut Vec<String>, tokens: &str) -> Result<(), ToolError> {
    for tok in tokens.split_whitespace() {
        validate_git_ref(tok)?;
        match tok {
            "--stat" => {
                if !args.iter().any(|a| a == "--stat") {
                    args.push(tok.to_owned());
                }
            }
            "--patch" => args.retain(|a| a != "--stat"),
            "--name-only" | "--name-status" | "--shortstat" => {
                args.retain(|a| a != "--stat");
                if !args.iter().any(|a| a == tok) {
                    args.push(tok.to_owned());
                }
            }
            other => args.push(other.to_owned()),
        }
    }
    Ok(())
}

fn validate_git_ref(value: &str) -> Result<(), ToolError> {
    if value.starts_with('-') && !SAFE_GIT_FLAGS.contains(&value) {
        return Err(ToolError::new(format!(
            "Unsupported git option '{value}' in read-only git inspection."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::parse_git_query;

    #[test]
    fn show_splits_revision_and_safe_flags_into_separate_arguments() {
        for raw in ["show:5a7fefdc --stat", "show 5a7fefdc --stat"] {
            let parsed = parse_git_query(raw, 50, None).expect(raw);
            assert_eq!(parsed.subcommand, "show");
            assert_eq!(parsed.args, vec!["show", "--stat", "5a7fefdc"], "{raw}");
        }
        let patch = parse_git_query("show:HEAD~1 --patch", 50, None).expect("patch");
        assert_eq!(patch.args, vec!["show", "HEAD~1"]);
        let names = parse_git_query("show:abc123 --name-only", 50, None).expect("names");
        assert_eq!(names.args, vec!["show", "abc123", "--name-only"]);
        let default_head = parse_git_query("show", 50, None).expect("head");
        assert_eq!(default_head.args, vec!["show", "--stat", "HEAD"]);
        let flag_only = parse_git_query("show --stat", 50, None).expect("flag only");
        assert_eq!(flag_only.args, vec!["show", "--stat", "HEAD"]);
        let diff = parse_git_query("diff:main --stat", 50, None).expect("diff stat");
        assert_eq!(diff.args, vec!["diff", "--stat", "main"]);
    }

    #[test]
    fn parse_git_query_accepts_dash_dash_pathspecs_and_blocks_unsafe_flags() {
        let diff_paths = parse_git_query("diff -- frontend/a.jsx frontend/b.jsx", 50, None)
            .expect("diff -- <paths>");
        assert_eq!(diff_paths.subcommand, "diff");
        assert_eq!(
            diff_paths.args,
            vec!["diff", "--stat", "--", "frontend/a.jsx", "frontend/b.jsx"]
        );

        let rev_and_path =
            parse_git_query("diff main -- frontend/a.jsx", 50, None).expect("diff <rev> -- <path>");
        assert_eq!(
            rev_and_path.args,
            vec!["diff", "--stat", "main", "--", "frontend/a.jsx"]
        );

        let patch_and_path = parse_git_query("diff --patch -- frontend/a.jsx", 50, None)
            .expect("diff --patch -- <path>");
        assert_eq!(patch_and_path.args, vec!["diff", "--", "frontend/a.jsx"]);

        let log_path = parse_git_query("log -n 5 -- docs", 50, None).expect("log -n 5 -- docs");
        assert_eq!(
            log_path.args,
            vec!["log", "--oneline", "--decorate", "-n", "5", "--", "docs"]
        );

        assert!(parse_git_query("diff --ext-diff -- frontend/a.jsx", 50, None).is_err());
        assert!(parse_git_query("show:HEAD --ext-diff", 50, None).is_err());
        assert!(parse_git_query("diff -- --exec=evil", 50, None).is_err());
    }
}
