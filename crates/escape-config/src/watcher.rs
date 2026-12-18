//! Lightweight polling file watcher for zero-restart external config reloads.
//!
//! Tracks `(exists, len, mtime_ms, sha256)` over all candidate config paths so
//! atomic renames, bind mounts, and container filesystems always trigger clean
//! live reloads without OS-specific `inotify` quirks.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use sha2::{Digest, Sha256};
use tokio::sync::watch;

use crate::ConfigService;

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileFingerprint {
    path: PathBuf,
    exists: bool,
    len: u64,
    mtime_ms: u128,
    hash: [u8; 32],
}

fn fingerprint_files(paths: &[PathBuf]) -> Vec<FileFingerprint> {
    paths
        .iter()
        .map(|path| {
            let Ok(meta) = std::fs::metadata(path) else {
                return FileFingerprint {
                    path: path.clone(),
                    exists: false,
                    len: 0,
                    mtime_ms: 0,
                    hash: [0_u8; 32],
                };
            };
            if !meta.is_file() {
                return FileFingerprint {
                    path: path.clone(),
                    exists: false,
                    len: 0,
                    mtime_ms: 0,
                    hash: [0_u8; 32],
                };
            }
            let mtime_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_millis());
            let hash = std::fs::read(path).map_or([0_u8; 32], |bytes| {
                let digest = Sha256::digest(bytes);
                let mut out = [0_u8; 32];
                out.copy_from_slice(&digest);
                out
            });
            FileFingerprint {
                path: path.clone(),
                exists: true,
                len: meta.len(),
                mtime_ms,
                hash,
            }
        })
        .collect()
}

/// Spawn a background polling watcher that reloads `config` whenever any
/// discovered config file changes on disk.
pub fn spawn_watcher(
    config: Arc<ConfigService>,
    interval: Duration,
    mut stop: watch::Receiver<bool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = fingerprint_files(&config.watched_paths());
        let mut ticker = tokio::time::interval(interval);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Consume immediate first tick.
        ticker.tick().await;
        loop {
            tokio::select! {
                () = async {
                    ticker.tick().await;
                } => {}
                changed = stop.changed() => {
                    if changed.is_err() || *stop.borrow() {
                        break;
                    }
                    continue;
                }
            }
            let paths = config.watched_paths();
            let paths_for_task = paths.clone();
            let Ok(current) =
                tokio::task::spawn_blocking(move || fingerprint_files(&paths_for_task)).await
            else {
                continue;
            };
            if current != last {
                last = current;
                match config.reload_from_disk("watcher") {
                    Ok(ev) => {
                        tracing::info!(
                            revision = ev.revision,
                            changed = ?ev.changed_keys,
                            "hot-reloaded configuration from disk"
                        );
                    }
                    Err(error) => {
                        tracing::warn!(%error, "config watcher reload failed; keeping active snapshot");
                    }
                }
            }
        }
    })
}
