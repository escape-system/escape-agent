//! Branch creation/checkout/deletion and remote fetch/pull/push operations.

use std::collections::HashMap;
use std::path::Path;

use escape_types::ApiError;
use serde_json::{Map, Value, json};

use super::{invalid, valid_ref_name};
use crate::data::vcs::git::{git_failure, run_git, run_git_network};

pub(in crate::data::vcs) async fn create_branch(
    root: &Path,
    name: &str,
    start_point: Option<&str>,
    checkout: bool,
) -> Result<(), ApiError> {
    if !valid_ref_name(name) {
        return Err(invalid(format!("Invalid branch name: {name}")));
    }
    if let Some(sp) = start_point.filter(|s| !s.trim().is_empty())
        && !valid_ref_name(sp)
    {
        return Err(invalid(format!("Invalid start point: {sp}")));
    }
    let mut args = if checkout {
        vec!["checkout", "-b", name]
    } else {
        vec!["branch", name]
    };
    if let Some(sp) = start_point.map(str::trim).filter(|s| !s.is_empty()) {
        args.push(sp);
    }
    let out = run_git(root, &args, 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git branch", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn checkout_branch(
    root: &Path,
    name: &str,
    create: bool,
    force: bool,
) -> Result<(), ApiError> {
    if !valid_ref_name(name) {
        return Err(invalid(format!("Invalid branch name: {name}")));
    }
    let mut args = vec!["checkout"];
    if force {
        args.push("-f");
    }
    if create {
        args.push("-b");
    }
    args.push(name);
    let out = run_git(root, &args, 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git checkout", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn delete_branch(
    root: &Path,
    name: &str,
    force: bool,
) -> Result<(), ApiError> {
    if !valid_ref_name(name) {
        return Err(invalid(format!("Invalid branch name: {name}")));
    }
    let flag = if force { "-D" } else { "-d" };
    let out = run_git(root, &["branch", flag, name], 16 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git branch -d", &out));
    }
    Ok(())
}

pub(in crate::data::vcs) async fn list_remotes(root: &Path) -> Result<Value, ApiError> {
    let out = run_git(root, &["remote", "-v"], 64 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git remote", &out));
    }
    let mut map: HashMap<String, (Option<String>, Option<String>)> = HashMap::new();
    for line in out.text().lines() {
        let mut parts = line.split_whitespace();
        let (Some(name), Some(url), Some(kind)) = (parts.next(), parts.next(), parts.next()) else {
            continue;
        };
        let entry = map.entry(name.to_owned()).or_default();
        if kind == "(fetch)" {
            entry.0 = Some(url.to_owned());
        } else if kind == "(push)" {
            entry.1 = Some(url.to_owned());
        }
    }
    let mut names: Vec<String> = map.keys().cloned().collect();
    names.sort();
    let mut rows = Vec::with_capacity(names.len());
    for name in names {
        let (fetch_url, push_url) = map.remove(&name).unwrap_or((None, None));
        let mut obj = Map::new();
        obj.insert("name".into(), json!(name));
        if let Some(u) = fetch_url {
            obj.insert("fetchUrl".into(), json!(u));
        }
        if let Some(u) = push_url {
            obj.insert("pushUrl".into(), json!(u));
        }
        rows.push(Value::Object(obj));
    }
    Ok(Value::Array(rows))
}

pub(in crate::data::vcs) async fn git_fetch(
    root: &Path,
    remote: Option<&str>,
    prune: bool,
) -> Result<Value, ApiError> {
    let mut args = vec!["fetch"];
    if prune {
        args.push("--prune");
    }
    if let Some(r) = remote.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_ref_name(r) {
            return Err(invalid(format!("Invalid remote: {r}")));
        }
        args.push(r);
    }
    let out = run_git_network(root, &args, 64 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git fetch", &out));
    }
    Ok(json!({ "ok": true, "output": out.message() }))
}

pub(in crate::data::vcs) async fn git_pull(
    root: &Path,
    remote: Option<&str>,
    branch: Option<&str>,
    rebase: bool,
) -> Result<Value, ApiError> {
    let mut args = vec!["pull"];
    if rebase {
        args.push("--rebase");
    }
    if let Some(r) = remote.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_ref_name(r) {
            return Err(invalid(format!("Invalid remote: {r}")));
        }
        args.push(r);
        if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
            if !valid_ref_name(b) {
                return Err(invalid(format!("Invalid branch: {b}")));
            }
            args.push(b);
        }
    }
    let out = run_git_network(root, &args, 64 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git pull", &out));
    }
    Ok(json!({ "ok": true, "output": out.text().trim() }))
}

pub(in crate::data::vcs) async fn git_push(
    root: &Path,
    remote: Option<&str>,
    branch: Option<&str>,
    set_upstream: bool,
    force_with_lease: bool,
) -> Result<Value, ApiError> {
    let mut args = vec!["push"];
    if set_upstream {
        args.push("-u");
    }
    if force_with_lease {
        args.push("--force-with-lease");
    }
    if let Some(r) = remote.map(str::trim).filter(|s| !s.is_empty()) {
        if !valid_ref_name(r) {
            return Err(invalid(format!("Invalid remote: {r}")));
        }
        args.push(r);
        if let Some(b) = branch.map(str::trim).filter(|s| !s.is_empty()) {
            if !valid_ref_name(b) {
                return Err(invalid(format!("Invalid branch: {b}")));
            }
            args.push(b);
        }
    }
    let out = run_git_network(root, &args, 64 * 1024).await?;
    if !out.ok() {
        return Err(git_failure("git push", &out));
    }
    Ok(json!({ "ok": true, "output": out.message() }))
}
