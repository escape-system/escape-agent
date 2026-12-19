//! Interactive Git operations split into cohesive modules under 500 lines.

mod branches;
mod history;
mod summary;
mod worktree_ops;

use std::path::Path;

use escape_types::ApiError;

use super::diff::confined;
use super::git::git_text;

pub(super) use branches::{
    checkout_branch, create_branch, delete_branch, git_fetch, git_pull, git_push, list_remotes,
};
pub(super) use history::{
    abort_operation, commit_detail, git_blame, git_log, list_conflicts, list_stashes,
    resolve_conflict, save_stash, stash_action,
};
pub(super) use summary::workspace_summary;
pub(super) use worktree_ops::{
    apply_hunk, create_commit, discard_paths, last_commit, stage_paths, unstage_paths,
};

pub(super) fn invalid(msg: impl Into<String>) -> ApiError {
    ApiError::new(400, "InvalidRequestError", msg.into())
}

pub(super) fn valid_ref_name(name: &str) -> bool {
    let trimmed = name.trim();
    !trimmed.is_empty()
        && !trimmed.starts_with('-')
        && !trimmed.contains('\0')
        && !trimmed.contains("..")
        && !trimmed.contains("//")
        && !trimmed.chars().any(char::is_control)
        && !trimmed.chars().any(char::is_whitespace)
}

pub(super) fn valid_oid(oid: &str) -> bool {
    let trimmed = oid.trim();
    (4..=64).contains(&trimmed.len()) && trimmed.chars().all(|c| c.is_ascii_hexdigit())
}

pub(super) fn validate_paths(root: &Path, paths: &[String]) -> Result<Vec<String>, ApiError> {
    let mut out = Vec::with_capacity(paths.len());
    for raw in paths {
        let p = raw.trim();
        if confined(root, p).is_none() {
            return Err(invalid(format!("Invalid repository path: {raw:?}")));
        }
        out.push(p.to_owned());
    }
    Ok(out)
}

pub(super) async fn repo_op_state(root: &Path) -> Option<&'static str> {
    let git_dir_text = git_text(root, &["rev-parse", "--git-dir"], 4096)
        .await
        .ok()
        .flatten()?;
    let raw = git_dir_text.trim();
    let git_dir = if Path::new(raw).is_absolute() {
        Path::new(raw).to_path_buf()
    } else {
        root.join(raw)
    };
    if tokio::fs::metadata(git_dir.join("MERGE_HEAD"))
        .await
        .is_ok()
    {
        Some("merge")
    } else if tokio::fs::metadata(git_dir.join("rebase-merge"))
        .await
        .is_ok()
        || tokio::fs::metadata(git_dir.join("rebase-apply"))
            .await
            .is_ok()
    {
        Some("rebase")
    } else if tokio::fs::metadata(git_dir.join("CHERRY_PICK_HEAD"))
        .await
        .is_ok()
    {
        Some("cherry-pick")
    } else if tokio::fs::metadata(git_dir.join("REVERT_HEAD"))
        .await
        .is_ok()
    {
        Some("revert")
    } else if tokio::fs::metadata(git_dir.join("BISECT_LOG"))
        .await
        .is_ok()
    {
        Some("bisect")
    } else {
        None
    }
}
