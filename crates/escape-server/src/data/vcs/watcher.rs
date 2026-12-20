//! Lightweight `.git/` change watcher emitting `vcs.branch.updated` and
//! `vcs.status.updated` SSE events without spawning `git` when nothing changed.

use std::time::Duration;

use escape_types::EventEnvelope;
use serde_json::{Map, json};
use tokio::sync::watch;

use crate::AppState;
use crate::data::location;
use crate::data::vcs::cache::{resolve_git_dir, snapshot};
use crate::data::vcs::git::{current_branch, repository_root};

const POLL_INTERVAL: Duration = Duration::from_millis(1500);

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
                    state.vcs_cache().invalidate_root(&root);
                    if state.bus().receiver_count() == 0 {
                        continue;
                    }
                    let resolved = location::resolve_async(
                        &state,
                        &axum::http::HeaderMap::new(),
                        None,
                        Some(&root.to_string_lossy()),
                    )
                    .await;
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
