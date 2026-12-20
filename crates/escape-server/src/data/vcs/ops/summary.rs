//! Rich workspace Git status summary (`--porcelain=v2 --branch -z`).

use std::collections::HashMap;
use std::path::Path;

use escape_types::ApiError;
use serde_json::{Map, Value, json};

use super::repo_op_state;
use crate::data::vcs::diff::untracked_stats_batch;
use crate::data::vcs::git::{git_failure, run_git};
use crate::data::vcs::{MAX_ENTRIES, MAX_STATUS_BYTES};

fn kind_from_code(byte: u8) -> &'static str {
    match byte {
        b'A' | b'?' => "added",
        b'D' => "deleted",
        b'R' => "renamed",
        b'C' => "copied",
        b'U' => "conflicted",
        _ => "modified",
    }
}

pub(super) async fn numstat_map(root: &Path, args: &[&str]) -> HashMap<String, (u64, u64)> {
    let Ok(output) = run_git(root, args, MAX_STATUS_BYTES).await else {
        return HashMap::new();
    };
    if !output.ok() {
        return HashMap::new();
    }
    let mut map = HashMap::new();
    for chunk in output
        .stdout
        .split(|b| *b == 0)
        .filter(|chunk| !chunk.is_empty())
    {
        let mut fields = chunk.splitn(3, |b| *b == b'\t');
        let (Some(add), Some(del), Some(file)) = (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        let parse = |raw: &[u8]| {
            std::str::from_utf8(raw)
                .ok()
                .and_then(|s| s.parse::<u64>().ok())
                .unwrap_or(0)
        };
        map.insert(
            String::from_utf8_lossy(file).into_owned(),
            (parse(add), parse(del)),
        );
    }
    map
}

fn entry_json(
    file: &str,
    status: &str,
    line_counts: (u64, u64),
    index_code: &str,
    worktree_code: &str,
    orig: Option<&str>,
) -> Value {
    let mut obj = Map::new();
    obj.insert("file".into(), json!(file));
    obj.insert("status".into(), json!(status));
    obj.insert("additions".into(), json!(line_counts.0));
    obj.insert("deletions".into(), json!(line_counts.1));
    obj.insert("indexCode".into(), json!(index_code));
    obj.insert("worktreeCode".into(), json!(worktree_code));
    if let Some(orig_path) = orig {
        obj.insert("origPath".into(), json!(orig_path));
    }
    Value::Object(obj)
}

#[derive(Default)]
struct BranchHeader {
    head_oid: Option<String>,
    branch: Option<String>,
    detached: bool,
    upstream: Option<String>,
    ahead: u64,
    behind: u64,
}

fn parse_branch_header(hdr: &mut BranchHeader, rest: &[u8]) {
    let line = String::from_utf8_lossy(rest);
    if let Some(v) = line.strip_prefix("branch.oid ") {
        if v != "(initial)" {
            hdr.head_oid = Some(v.to_owned());
        }
    } else if let Some(v) = line.strip_prefix("branch.head ") {
        if v == "(detached)" {
            hdr.detached = true;
        } else {
            hdr.branch = Some(v.to_owned());
        }
    } else if let Some(v) = line.strip_prefix("branch.upstream ") {
        hdr.upstream = Some(v.to_owned());
    } else if let Some(v) = line.strip_prefix("branch.ab ") {
        for part in v.split_whitespace() {
            if let Some(n) = part.strip_prefix('+') {
                hdr.ahead = n.parse().unwrap_or(0);
            } else if let Some(n) = part.strip_prefix('-') {
                hdr.behind = n.parse().unwrap_or(0);
            }
        }
    }
}

fn push_tracked_entries<'a>(
    rec: &[u8],
    tag: u8,
    records: &mut impl Iterator<Item = &'a [u8]>,
    staged_stats: &HashMap<String, (u64, u64)>,
    unstaged_stats: &HashMap<String, (u64, u64)>,
    staged: &mut Vec<Value>,
    unstaged: &mut Vec<Value>,
) {
    let line = String::from_utf8_lossy(rec);
    let mut parts = line.splitn(if tag == b'2' { 10 } else { 9 }, ' ');
    let _ = parts.next();
    let xy = parts.next().unwrap_or("..").as_bytes();
    let x = xy.first().copied().unwrap_or(b'.');
    let y = xy.get(1).copied().unwrap_or(b'.');
    for _ in 0..(if tag == b'2' { 7 } else { 6 }) {
        let _ = parts.next();
    }
    let Some(file) = parts.next() else { return };
    let orig = (tag == b'2')
        .then(|| records.next())
        .flatten()
        .map(|raw| String::from_utf8_lossy(raw).into_owned());
    let idx_str = String::from(char::from(x));
    let wt_str = String::from(char::from(y));
    if x != b'.' && staged.len() < MAX_ENTRIES {
        let line_counts = staged_stats.get(file).copied().unwrap_or((0, 0));
        staged.push(entry_json(
            file,
            kind_from_code(x),
            line_counts,
            &idx_str,
            &wt_str,
            orig.as_deref(),
        ));
    }
    if y != b'.' && unstaged.len() < MAX_ENTRIES {
        let line_counts = unstaged_stats.get(file).copied().unwrap_or((0, 0));
        unstaged.push(entry_json(
            file,
            kind_from_code(y),
            line_counts,
            &idx_str,
            &wt_str,
            orig.as_deref(),
        ));
    }
}

/// Rich VCS summary for the upgraded Source Control panel.
pub(in crate::data::vcs) async fn workspace_summary(root: &Path) -> Result<Value, ApiError> {
    let (status_out, staged_stats, unstaged_stats, state) = tokio::join!(
        run_git(
            root,
            &[
                "status",
                "--porcelain=v2",
                "--branch",
                "--untracked-files=all",
                "-z",
            ],
            MAX_STATUS_BYTES,
        ),
        numstat_map(
            root,
            &["diff", "--cached", "--no-renames", "--numstat", "-z"],
        ),
        numstat_map(root, &["diff", "--no-renames", "--numstat", "-z"]),
        repo_op_state(root),
    );
    let output = status_out?;
    if !output.ok() {
        return Err(git_failure("git status", &output));
    }

    let mut hdr = BranchHeader::default();
    let mut conflicted = Vec::<Value>::new();
    let mut staged = Vec::<Value>::new();
    let mut unstaged = Vec::<Value>::new();
    let mut untracked_files = Vec::<String>::new();

    let mut records = output.stdout.split(|b| *b == 0);
    while let Some(rec) = records.next() {
        if rec.is_empty() {
            continue;
        }
        if let Some(rest) = rec.strip_prefix(b"# ") {
            parse_branch_header(&mut hdr, rest);
            continue;
        }

        let tag = rec[0];
        if tag == b'?' && rec.len() > 2 && untracked_files.len() < MAX_ENTRIES {
            let file = String::from_utf8_lossy(&rec[2..]).into_owned();
            untracked_files.push(file);
        } else if (tag == b'1' || tag == b'2') && rec.len() > 4 {
            push_tracked_entries(
                rec,
                tag,
                &mut records,
                &staged_stats,
                &unstaged_stats,
                &mut staged,
                &mut unstaged,
            );
        } else if tag == b'u' && rec.len() > 4 && conflicted.len() < MAX_ENTRIES {
            conflicted.push(parse_unmerged_entry(rec));
        }
    }

    let untracked_counts = untracked_stats_batch(root, &untracked_files).await;
    let untracked: Vec<Value> = untracked_files
        .into_iter()
        .map(|file| {
            let line_counts = untracked_counts.get(&file).copied().unwrap_or((0, 0));
            entry_json(&file, "added", line_counts, "?", "?", None)
        })
        .collect();

    let mut out = Map::new();
    if let Some(b) = hdr.branch {
        out.insert("branch".into(), json!(b));
    }
    if let Some(u) = hdr.upstream {
        out.insert("upstream".into(), json!(u));
    }
    if let Some(h) = hdr.head_oid {
        out.insert("headOid".into(), json!(h));
    }
    if let Some(s) = state {
        out.insert("state".into(), json!(s));
    }
    out.insert("detached".into(), json!(hdr.detached));
    out.insert("ahead".into(), json!(hdr.ahead));
    out.insert("behind".into(), json!(hdr.behind));
    out.insert("conflicted".into(), Value::Array(conflicted));
    out.insert("staged".into(), Value::Array(staged));
    out.insert("unstaged".into(), Value::Array(unstaged));
    out.insert("untracked".into(), Value::Array(untracked));
    Ok(Value::Object(out))
}

fn parse_unmerged_entry(rec: &[u8]) -> Value {
    let line = String::from_utf8_lossy(rec);
    let mut parts = line.splitn(11, ' ');
    let _ = parts.next();
    let xy = parts.next().unwrap_or("UU");
    for _ in 0..8 {
        let _ = parts.next();
    }
    let file = parts.next().unwrap_or("");
    let idx_str = xy
        .chars()
        .next()
        .map_or_else(|| "U".to_owned(), String::from);
    let wt_str = xy
        .chars()
        .nth(1)
        .map_or_else(|| "U".to_owned(), String::from);
    entry_json(file, "conflicted", (0, 0), &idx_str, &wt_str, None)
}
