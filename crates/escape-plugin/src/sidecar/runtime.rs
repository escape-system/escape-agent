//! Sidecar runtime discovery.
//!
//! The sidecar runs upstream plugin code, which needs Bun APIs. We prefer
//! `bun`, then `node` (with the compatibility shim shipped by the JS host).
//! Discovery is a PATH lookup only: the Rust process never runs npm.

use std::ffi::OsStr;
use std::path::PathBuf;

#[cfg(windows)]
const RUNTIME_SUFFIXES: &[&str] = &[".exe", ".cmd", ".bat"];
#[cfg(not(windows))]
const RUNTIME_SUFFIXES: &[&str] = &[""];

/// Runtime basenames in preference order.
const RUNTIMES: &[&str] = &["bun", "node"];

/// Find `bun` or `node` on the process PATH.
#[must_use]
pub fn detect_runtime() -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    detect_runtime_in(&path)
}

/// Find `bun` or `node` on an explicit PATH value. Returns `None` when neither
/// exists; callers mark JS plugins `failed (runtime unavailable)` and keep
/// serving native plugins.
#[must_use]
pub fn detect_runtime_in(path: &OsStr) -> Option<PathBuf> {
    let directories: Vec<PathBuf> = std::env::split_paths(path).collect();
    find_runtime_in(&directories, RUNTIME_SUFFIXES)
}

fn find_runtime_in(directories: &[PathBuf], suffixes: &[&str]) -> Option<PathBuf> {
    for runtime in RUNTIMES {
        for directory in directories {
            for suffix in suffixes {
                let candidate = directory.join(format!("{runtime}{suffix}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static NEXT_DIR: AtomicU64 = AtomicU64::new(0);

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "escape-plugin-runtime-{label}-{}-{id}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn touch(&self, name: &str) -> PathBuf {
            let path = self.0.join(name);
            std::fs::write(&path, b"").expect("write temp file");
            path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn windows_suffix_scan_prefers_exe_then_cmd() {
        let dir = TempDir::new("suffixes");
        let cmd = dir.touch("bun.cmd");
        let suffixes = [".exe", ".cmd", ".bat"];
        assert_eq!(
            find_runtime_in(std::slice::from_ref(&dir.0), &suffixes),
            Some(cmd)
        );
        let exe = dir.touch("bun.exe");
        assert_eq!(
            find_runtime_in(std::slice::from_ref(&dir.0), &suffixes),
            Some(exe)
        );
    }

    #[test]
    fn finds_bun_before_node_on_path() {
        let first = TempDir::new("first");
        let second = TempDir::new("second");
        let node = second.touch("node");
        assert_eq!(
            find_runtime_in(&[first.0.clone(), second.0.clone()], &[""]),
            Some(node)
        );
        let bun = first.touch("bun");
        assert_eq!(
            find_runtime_in(&[first.0.clone(), second.0.clone()], &[""]),
            Some(bun)
        );
    }
}
