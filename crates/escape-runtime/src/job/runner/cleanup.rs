use std::fs;
use std::path::Path;
use std::time::Duration;

use crate::job::JOB_DIR;

/// Prunes stale job capture files older than `max_age` under `<temp>/escape-agent-jobs`.
pub fn cleanup_stale_job_logs(max_age: Duration) -> usize {
    cleanup_dir_logs(&std::env::temp_dir().join(JOB_DIR), max_age)
        + cleanup_dir_logs(&std::env::temp_dir().join("escape-agent-lanes"), max_age)
}

/// Compat alias.
pub fn cleanup_stale_lane_logs(max_age: Duration) -> usize {
    cleanup_stale_job_logs(max_age)
}

fn cleanup_dir_logs(directory: &Path, max_age: Duration) -> usize {
    let Ok(entries) = fs::read_dir(directory) else {
        return 0;
    };
    let cutoff = std::time::SystemTime::now().checked_sub(max_age);
    let mut removed = 0usize;
    for entry in entries.flatten() {
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("log") {
            continue;
        }
        let stale = match (entry.metadata().and_then(|m| m.modified()), cutoff) {
            (Ok(modified), Some(limit)) => modified < limit,
            _ => false,
        };
        if stale && fs::remove_file(&path).is_ok() {
            removed += 1;
        }
    }
    removed
}
