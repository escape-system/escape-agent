//! Staging, unstaging, discard, hunk apply, and commit operations.

use std::path::Path;

use escape_types::ApiError;
use serde_json::{Map, Value, json};

use super::{invalid, validate_paths};
use crate::data::vcs::diff::confined;
use crate::data::vcs::git::{git_failure, git_text, has_head, run_git, run_git_stdin};

pub(in crate::data::vcs) async fn stage_paths(
    root: &Path,
    paths: &[String],
    all: bool,
) -> Result<(), ApiError> {
    if all {
        let out = run_git(root, &["add", "-A"], 16 * 1024).await?;
        if !out.ok() {
            return Err(git_failure("git add -A", &out));
        }
        return Ok(());
    }
    let clean = validate_paths(root, paths)?;
    if clean.is_empty() {
        return Err(invalid("No paths provided to stage"));
    }
    let mut args = vec!["add", "--"];
    args.extend(clean.iter().map(String::as_str));
    let out = run_git(root, &args, 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git add", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn unstage_paths(
    root: &Path,
    paths: &[String],
    all: bool,
) -> Result<(), ApiError> {
    let head = has_head(root).await?;
    if all {
        let out = if head {
            run_git(root, &["reset", "HEAD", "--", "."], 16 * 1024).await?
        } else {
            run_git(root, &["rm", "-r", "--cached", "--", "."], 16 * 1024).await?
        };
        if !out.ok() {
            return Err(git_failure("git unstage", &out));
        }
        return Ok(());
    }
    let clean = validate_paths(root, paths)?;
    if clean.is_empty() {
        return Err(invalid("No paths provided to unstage"));
    }
    let mut args: Vec<&str> = if head {
        vec!["reset", "HEAD", "--"]
    } else {
        vec!["rm", "--cached", "--"]
    };
    args.extend(clean.iter().map(String::as_str));
    let out = run_git(root, &args, 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git unstage", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn discard_paths(
    root: &Path,
    paths: &[String],
    untracked: bool,
    all: bool,
) -> Result<(), ApiError> {
    if all {
        let out = run_git(root, &["checkout", "--", "."], 16 * 1024).await?;
        if !out.ok() {
            return Err(git_failure("git checkout", &out));
        }
        if untracked {
            let clean_out = run_git(root, &["clean", "-fd"], 16 * 1024).await?;
            if !clean_out.ok() {
                return Err(git_failure("git clean", &clean_out));
            }
        }
        return Ok(());
    }
    let clean = validate_paths(root, paths)?;
    if clean.is_empty() {
        return Err(invalid("No paths provided to discard"));
    }
    if untracked {
        for rel in &clean {
            if let Some(full) = confined(root, rel)
                && let Ok(meta) = tokio::fs::symlink_metadata(&full).await
            {
                if meta.is_dir() {
                    let _ = tokio::fs::remove_dir_all(&full).await;
                } else {
                    let _ = tokio::fs::remove_file(&full).await;
                }
            }
        }
        return Ok(());
    }
    let mut args = vec!["checkout", "--"];
    args.extend(clean.iter().map(String::as_str));
    let out = run_git(root, &args, 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git checkout", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn apply_hunk(
    root: &Path,
    action: &str,
    patch: &str,
) -> Result<(), ApiError> {
    if patch.trim().is_empty() {
        return Err(invalid("Patch must not be empty"));
    }
    let args: &[&str] = match action {
        "stage" => &["apply", "--cached", "--unidiff-zero", "-"],
        "unstage" => &["apply", "--cached", "--reverse", "--unidiff-zero", "-"],
        "discard" => &["apply", "--reverse", "--unidiff-zero", "-"],
        other => return Err(invalid(format!("Invalid hunk action: {other}"))),
    };
    let normalized = if patch.ends_with('\n') {
        patch.to_owned()
    } else {
        format!("{patch}\n")
    };
    let out = run_git_stdin(root, args, normalized.as_bytes(), 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git apply", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn create_commit(
    root: &Path,
    message: &str,
    amend: bool,
    signoff: bool,
    all: bool,
) -> Result<Value, ApiError> {
    let trimmed = message.trim();
    if trimmed.is_empty() && !amend {
        return Err(invalid("Commit message must not be empty"));
    }
    let mut args = vec!["commit"];
    if all {
        args.push("-a");
    }
    if amend {
        args.push("--amend");
    }
    if signoff {
        args.push("--signoff");
    }
    if trimmed.is_empty() && amend {
        args.push("--no-edit");
    } else {
        args.push("-F");
        args.push("-");
    }
    let out = if trimmed.is_empty() {
        run_git(root, &args, 32 * 1024).await?
    } else {
        run_git_stdin(root, &args, trimmed.as_bytes(), 32 * 1024).await?
    };
    if !out.ok() {
        return Err(git_failure("git commit", &out));
    }
    last_commit(root).await
}

pub(in crate::data::vcs) async fn last_commit(root: &Path) -> Result<Value, ApiError> {
    let Some(text) = git_text(
        root,
        &[
            "log",
            "-1",
            "--format=%H%x1f%h%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b",
        ],
        64 * 1024,
    )
    .await?
    else {
        return Err(ApiError::not_found("NotFoundError", "No commits yet"));
    };
    let mut fields = text.splitn(7, '\x1f');
    let oid = fields.next().unwrap_or("").trim();
    let short_oid = fields.next().unwrap_or("").trim();
    let author = fields.next().unwrap_or("").trim();
    let email = fields.next().unwrap_or("").trim();
    let date = fields.next().unwrap_or("").trim();
    let subject = fields.next().unwrap_or("").trim();
    let body = fields.next().unwrap_or("").trim();
    let mut obj = Map::new();
    obj.insert("oid".into(), json!(oid));
    obj.insert("shortOid".into(), json!(short_oid));
    obj.insert("author".into(), json!(author));
    obj.insert("email".into(), json!(email));
    obj.insert("date".into(), json!(date));
    obj.insert("subject".into(), json!(subject));
    if !body.is_empty() {
        obj.insert("body".into(), json!(body));
    }
    Ok(Value::Object(obj))
}
