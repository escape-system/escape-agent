//! Lightweight `.git/` change watcher emitting `vcs.branch.updated` and
//! `vcs.status.updated` SSE events without spawning `git` when nothing changed.

use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use escape_types::EventEnvelope;
use serde_json::{Map, json};
use tokio::sync::watch;

use crate::AppState;
use crate::data::location;
use crate::data::vcs::git::{current_branch, repository_root};

const POLL_INTERVAL: Duration = Duration::from_millis(1500);

#[derive(Debug, Default, PartialEq, Eq)]
struct GitStamp {
    head: Option<String>,
    index: Option<(u64, u128)>,
    packed_refs: Option<(u64, u128)>,
    merge_head: bool,
    rebase: bool,
    cherry_pick: bool,
}

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((meta.len(), mtime))
}

fn snapshot(git_dir: &Path) -> GitStamp {
    GitStamp {
        head: std::fs::read_to_string(git_dir.join("HEAD")).ok(),
        index: file_stamp(&git_dir.join("index")),
        packed_refs: file_stamp(&git_dir.join("packed-refs")),
        merge_head: git_dir.join("MERGE_HEAD").exists(),
        rebase: git_dir.join("rebase-merge").exists() || git_dir.join("rebase-apply").exists(),
        cherry_pick: git_dir.join("CHERRY_PICK_HEAD").exists(),
    }
}

fn resolve_git_dir(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    if dot_git.is_dir() {
        return Some(dot_git);
    }
    let content = std::fs::read_to_string(&dot_git).ok()?;
    let raw = content.trim().strip_prefix("gitdir:")?.trim();
    let candidate = PathBuf::from(raw);
    Some(if candidate.is_absolute() {
        candidate
    } else {
        root.join(candidate)
    })
}

/// Spawn a lightweight background poller for the server's primary directory.
pub fn spawn_vcs_watcher(state: AppState, mut stop: watch::Receiver<bool>) {
    tokio::spawn(async move {
        let dir = state.directory().to_path_buf();
        let Ok(Some(root)) = repository_root(&dir).await else {
            return;
        };
        let Some(git_dir) = resolve_git_dir(&root) else {
            return;
        };
        let mut last = snapshot(&git_dir);
        let mut interval = tokio::time::interval(POLL_INTERVAL);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            tokio::select! {
                _ = stop.changed() => {
                    if *stop.borrow() {
                        break;
                    }
                }
                _ = interval.tick() => {
                    let gd = git_dir.clone();
                    let next = tokio::task::spawn_blocking(move || snapshot(&gd))
                        .await
                        .unwrap_or_default();
                    if next == last {
                        continue;
                    }
                    let branch_changed = next.head != last.head;
                    last = next;
                    if state.bus().receiver_count() == 0 {
                        continue;
                    }
                    let resolved = location::resolve(&state, &axum::http::HeaderMap::new(), None, Some(&root.to_string_lossy()));
                    if branch_changed {
                        let branch = current_branch(&root).await.ok().flatten();
                        let mut payload = Map::new();
                        if let Some(name) = branch {
                            payload.insert("name".into(), json!(name));
                        }
                        state.publish(EventEnvelope::from_parts(
                            escape_types::EventId::new(),
                            Some(escape_types::now_millis()),
                            "vcs.branch.updated",
                            None,
                            Some(resolved.event()),
                            serde_json::Value::Object(payload),
                            None,
                        ));
                    }
                    state.publish(EventEnvelope::from_parts(
                        escape_types::EventId::new(),
                        Some(escape_types::now_millis()),
                        "vcs.status.updated",
                        None,
                        Some(resolved.event()),
                        json!({}),
                        None,
                    ));
                }
            }
        }
    });
}
