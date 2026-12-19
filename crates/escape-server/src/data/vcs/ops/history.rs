//! Commit log, commit detail, conflict resolution, abort, stash, and blame.

use std::path::Path;

use escape_types::ApiError;
use serde_json::{Map, Value, json};

use super::summary::numstat_map;
use super::{invalid, repo_op_state, valid_oid, valid_ref_name};
use crate::data::vcs::diff::confined;
use crate::data::vcs::git::{git_failure, has_head, run_git};
use crate::data::vcs::{MAX_DIFF_BYTES, MAX_FILE_PATCH_BYTES, MAX_STATUS_BYTES};

pub(in crate::data::vcs) async fn git_log(
    root: &Path,
    reference: Option<&str>,
    path: Option<&str>,
    search: Option<&str>,
    limit: usize,
    skip: usize,
) -> Result<Value, ApiError> {
    if !has_head(root).await? {
        return Ok(Value::Array(Vec::new()));
    }
    let limit = limit.clamp(1, 200);
    let max_count = format!("--max-count={limit}");
    let skip_arg = format!("--skip={skip}");
    let mut args = vec![
        "log",
        "--topo-order",
        &max_count,
        &skip_arg,
        "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%D%x1f%s%x1e",
    ];
    let grep_arg;
    if let Some(q) = search.map(str::trim).filter(|s| !s.is_empty()) {
        grep_arg = format!("--grep={q}");
        args.push("--regexp-ignore-case");
        args.push(&grep_arg);
    }
    if let Some(r) = reference.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_ref_name(r) {
            return Err(invalid(format!("Invalid ref: {r}")));
        }
        args.push(r);
    }
    if let Some(p) = path.map(str::trim).filter(|s| !s.is_empty()) {
        if confined(root, p).is_none() {
            return Err(invalid(format!("Invalid path: {p}")));
        }
        args.push("--");
        args.push(p);
    }
    let out = run_git(root, &args, 2 * 1024 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git log", &out));
    }
    let mut commits = Vec::new();
    for raw in out.text().split('\x1e') {
        let rec = raw.trim();
        if rec.is_empty() {
            continue;
        }
        let mut fields = rec.splitn(8, '\x1f');
        let oid = fields.next().unwrap_or("").trim();
        if oid.is_empty() {
            continue;
        }
        let short_oid = fields.next().unwrap_or("").trim();
        let parents: Vec<String> = fields
            .next()
            .unwrap_or("")
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let author = fields.next().unwrap_or("").trim();
        let email = fields.next().unwrap_or("").trim();
        let date = fields.next().unwrap_or("").trim();
        let refs: Vec<String> = fields
            .next()
            .unwrap_or("")
            .split(',')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let subject = fields.next().unwrap_or("").trim();
        commits.push(json!({
            "oid": oid,
            "shortOid": short_oid,
            "parents": parents,
            "author": author,
            "email": email,
            "date": date,
            "refs": refs,
            "subject": subject,
        }));
    }
    Ok(Value::Array(commits))
}

fn split_commit_files(
    patch_text: &str,
    truncated: bool,
    stats: &std::collections::HashMap<String, (u64, u64)>,
) -> Vec<Value> {
    let mut files = Vec::new();
    let mut current_file: Option<String> = None;
    let mut start = 0_usize;
    let mut offset = 0_usize;
    for line in patch_text.split_inclusive('\n') {
        if let Some(rest) = line.strip_prefix("diff --git a/") {
            if let Some(prev) = current_file.take() {
                let (add, del) = stats.get(&prev).copied().unwrap_or((0, 0));
                files.push(json!({
                    "file": prev,
                    "patch": &patch_text[start..offset],
                    "additions": add,
                    "deletions": del,
                    "status": "modified",
                }));
            }
            if let Some((a, _)) = rest.split_once(" b/") {
                current_file = Some(a.to_owned());
                start = offset;
            }
        }
        offset += line.len();
    }
    if !truncated && let Some(prev) = current_file {
        let (add, del) = stats.get(&prev).copied().unwrap_or((0, 0));
        files.push(json!({
            "file": prev,
            "patch": &patch_text[start..],
            "additions": add,
            "deletions": del,
            "status": "modified",
        }));
    }
    files
}

pub(in crate::data::vcs) async fn commit_detail(root: &Path, oid: &str) -> Result<Value, ApiError> {
    if !valid_oid(oid) {
        return Err(invalid(format!("Invalid commit id: {oid}")));
    }
    let meta_out = run_git(
        root,
        &[
            "show",
            "--no-patch",
            "--format=%H%x1f%h%x1f%P%x1f%an%x1f%ae%x1f%aI%x1f%s%x1f%b",
            oid,
            "--",
        ],
        64 * 1024,
    )
    .await?;
    if !meta_out.ok() {
        return Err(git_failure("git show", &meta_out));
    }
    let text = meta_out.text();
    let mut fields = text.splitn(8, '\x1f');
    let full_oid = fields.next().unwrap_or("").trim();
    let short_oid = fields.next().unwrap_or("").trim();
    let parents: Vec<String> = fields
        .next()
        .unwrap_or("")
        .split_whitespace()
        .map(str::to_owned)
        .collect();
    let author = fields.next().unwrap_or("").trim();
    let email = fields.next().unwrap_or("").trim();
    let date = fields.next().unwrap_or("").trim();
    let subject = fields.next().unwrap_or("").trim();
    let body = fields.next().unwrap_or("").trim();

    let patch_args = [
        "-c",
        "core.quotepath=false",
        "show",
        "--patch",
        "--no-ext-diff",
        "--format=",
        "--unified=3",
        oid,
        "--",
    ];
    let stat_args = ["show", "--numstat", "--format=", "-z", oid, "--"];
    let (patch_out, stats) = tokio::join!(
        run_git(root, &patch_args, MAX_DIFF_BYTES),
        numstat_map(root, &stat_args),
    );
    let patch_out = patch_out?;
    let files = split_commit_files(&patch_out.text(), patch_out.truncated, &stats);

    let mut obj = Map::new();
    obj.insert("oid".into(), json!(full_oid));
    obj.insert("shortOid".into(), json!(short_oid));
    obj.insert("parents".into(), json!(parents));
    obj.insert("author".into(), json!(author));
    obj.insert("email".into(), json!(email));
    obj.insert("date".into(), json!(date));
    obj.insert("subject".into(), json!(subject));
    if !body.is_empty() {
        obj.insert("body".into(), json!(body));
    }
    obj.insert("files".into(), Value::Array(files));
    Ok(Value::Object(obj))
}

pub(in crate::data::vcs) async fn list_conflicts(root: &Path) -> Result<Value, ApiError> {
    let (state, out) = tokio::join!(
        repo_op_state(root),
        run_git(
            root,
            &["diff", "--name-only", "--diff-filter=U", "-z"],
            MAX_STATUS_BYTES,
        ),
    );
    let out = out?;
    let files: Vec<String> = out
        .stdout
        .split(|b| *b == 0)
        .filter(|c| !c.is_empty())
        .map(|c| String::from_utf8_lossy(c).into_owned())
        .collect();
    let mut obj = Map::new();
    if let Some(s) = state {
        obj.insert("state".into(), json!(s));
    }
    obj.insert("files".into(), json!(files));
    Ok(Value::Object(obj))
}

pub(in crate::data::vcs) async fn resolve_conflict(
    root: &Path,
    path: &str,
    strategy: &str,
) -> Result<(), ApiError> {
    if confined(root, path).is_none() {
        return Err(invalid(format!("Invalid conflict path: {path}")));
    }
    let flag = match strategy {
        "ours" => "--ours",
        "theirs" => "--theirs",
        other => return Err(invalid(format!("Invalid strategy: {other}"))),
    };
    let out = run_git(root, &["checkout", flag, "--", path], 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git checkout conflict", &out));
    }
    let add = run_git(root, &["add", "--", path], 16 * 1024).await?;
    if !add.ok() {
        return Err(git_failure("git add conflict", &add));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn abort_operation(root: &Path) -> Result<Value, ApiError> {
    let Some(state) = repo_op_state(root).await else {
        return Err(invalid(
            "No merge, rebase, cherry-pick, or revert in progress",
        ));
    };
    let args: &[&str] = match state {
        "merge" => &["merge", "--abort"],
        "rebase" => &["rebase", "--abort"],
        "cherry-pick" => &["cherry-pick", "--abort"],
        "revert" => &["revert", "--abort"],
        "bisect" => &["bisect", "reset"],
        _ => return Err(invalid(format!("Unsupported abort state: {state}"))),
    };
    let out = run_git(root, args, 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git abort", &out));
    }
    Ok(json!({ "ok": true, "aborted": state }))
}

pub(in crate::data::vcs) async fn list_stashes(root: &Path) -> Result<Value, ApiError> {
    let out = run_git(
        root,
        &["stash", "list", "--format=%gd%x1f%H%x1f%aI%x1f%gs"],
        256 * 1024,
    )
    .await?;
    if !out.ok() {
        return Err(git_failure("git stash list", &out));
    }
    let mut rows = Vec::new();
    for (idx, line) in out.text().lines().enumerate() {
        if line.trim().is_empty() {
            continue;
        }
        let mut fields = line.splitn(4, '\x1f');
        let reference = fields.next().unwrap_or("").trim();
        let oid = fields.next().unwrap_or("").trim();
        let date = fields.next().unwrap_or("").trim();
        let message = fields.next().unwrap_or("").trim();
        rows.push(json!({
            "index": idx,
            "ref": reference,
            "oid": oid,
            "date": date,
            "message": message,
        }));
    }
    Ok(Value::Array(rows))
}

pub(in crate::data::vcs) async fn save_stash(
    root: &Path,
    message: Option<&str>,
    include_untracked: bool,
) -> Result<(), ApiError> {
    let mut args = vec!["stash", "push"];
    if include_untracked {
        args.push("-u");
    }
    if let Some(msg) = message.map(str::trim).filter(|s| !s.is_empty()) {
        args.push("-m");
        args.push(msg);
    }
    let out = run_git(root, &args, 32 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git stash push", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn stash_action(
    root: &Path,
    index: usize,
    action: &str,
) -> Result<Value, ApiError> {
    let reference = format!("stash@{{{index}}}");
    match action {
        "apply" | "pop" | "drop" => {
            let out = run_git(root, &["stash", action, &reference], 32 * 1024).await?;
            if !out.ok() {
                return Err(git_failure("git stash", &out));
            }
            Ok(json!({ "ok": true, "ref": reference }))
        }
        "diff" => {
            let out = run_git(
                root,
                &[
                    "-c",
                    "core.quotepath=false",
                    "stash",
                    "show",
                    "--patch",
                    "--include-untracked",
                    "--unified=3",
                    &reference,
                ],
                MAX_FILE_PATCH_BYTES,
            )
            .await?;
            if !out.ok() {
                return Err(git_failure("git stash show", &out));
            }
            Ok(json!({ "ref": reference, "patch": out.text() }))
        }
        other => Err(invalid(format!("Invalid stash action: {other}"))),
    }
}

pub(in crate::data::vcs) async fn git_blame(
    root: &Path,
    path: &str,
    rev: Option<&str>,
) -> Result<Value, ApiError> {
    if confined(root, path).is_none() {
        return Err(invalid(format!("Invalid path: {path}")));
    }
    let mut args = vec!["blame", "--line-porcelain"];
    if let Some(r) = rev.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_ref_name(r) {
            return Err(invalid(format!("Invalid revision: {r}")));
        }
        args.push(r);
    }
    args.extend(["--", path]);
    let out = run_git(root, &args, MAX_FILE_PATCH_BYTES).await?;
    if !out.ok() {
        return Err(git_failure("git blame", &out));
    }
    let mut lines = Vec::new();
    let mut oid = String::new();
    let mut author = String::new();
    let mut author_time = 0_i64;
    let mut summary = String::new();
    let mut final_line = 0_u64;
    for raw in out.text().lines() {
        if raw.starts_with('\t') {
            lines.push(json!({
                "oid": oid,
                "shortOid": oid.get(..8).unwrap_or(&oid),
                "author": author,
                "time": author_time,
                "summary": summary,
                "line": final_line,
            }));
            continue;
        }
        if let Some(val) = raw.strip_prefix("author ") {
            val.clone_into(&mut author);
        } else if let Some(val) = raw.strip_prefix("author-time ") {
            author_time = val.parse().unwrap_or(0);
        } else if let Some(val) = raw.strip_prefix("summary ") {
            val.clone_into(&mut summary);
        } else {
            let mut parts = raw.split_whitespace();
            if let (Some(h), Some(_orig), Some(fin)) = (parts.next(), parts.next(), parts.next())
                && h.len() >= 40
                && h.chars().all(|c| c.is_ascii_hexdigit())
            {
                h.clone_into(&mut oid);
                final_line = fin.parse().unwrap_or(0);
            }
        }
    }
    Ok(Value::Array(lines))
}
