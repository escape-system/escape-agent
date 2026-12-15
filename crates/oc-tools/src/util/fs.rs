use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, OnceLock};

use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard};

use super::path::{lexical_absolute, missing_path_message};
use super::{COUNTER, unique};
use crate::ToolError;

fn file_lock_key(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| lexical_absolute(path))
}

/// Acquire per-file async locks in deterministic sorted order so concurrent
/// `edit`, `write`, and `patch` tool calls within the same turn (or across
/// sessions) serialize mutations to the same file without deadlocking or
/// silently overwriting earlier edits.
pub async fn lock_files(paths: &[PathBuf]) -> Vec<OwnedMutexGuard<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<PathBuf, Arc<AsyncMutex<()>>>>> = OnceLock::new();
    let map = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut keys: Vec<PathBuf> = paths.iter().map(|path| file_lock_key(path)).collect();
    keys.sort();
    keys.dedup();
    let mutexes: Vec<Arc<AsyncMutex<()>>> = {
        let mut guard = map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        keys.into_iter()
            .map(|key| {
                Arc::clone(
                    guard
                        .entry(key)
                        .or_insert_with(|| Arc::new(AsyncMutex::new(()))),
                )
            })
            .collect()
    };
    let mut guards = Vec::with_capacity(mutexes.len());
    for mutex in mutexes {
        guards.push(mutex.lock_owned().await);
    }
    guards
}

/// Acquire the per-file async lock for a single `path`.
pub async fn lock_file(path: &Path) -> OwnedMutexGuard<()> {
    lock_files(&[path.to_path_buf()])
        .await
        .into_iter()
        .next()
        .expect("single file lock")
}

/// Write `bytes` via a temp file in the destination directory followed by a
/// rename. Parent directories are created. On Windows a rename over an
/// existing file falls back to remove-then-rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let parent = match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent,
        _ => Path::new("."),
    };
    fs::create_dir_all(parent)?;
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("file");
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = parent.join(format!(".{name}.tmp-{}-{counter}", std::process::id()));
    let result = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        match fs::rename(&temp, path) {
            Ok(()) => Ok(()),
            Err(error) => {
                #[cfg(windows)]
                {
                    if path.exists() {
                        fs::remove_file(path)?;
                        return fs::rename(&temp, path);
                    }
                }
                Err(error)
            }
        }
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

/// Read a file's bytes within `base`, mapping common failures cleanly.
pub fn read_file_in(base: &Path, path: &Path, display: &str) -> Result<Vec<u8>, ToolError> {
    read_file_inner(Some(base), path, display)
}

/// Read a file's bytes, mapping the common failures to tool messages.
pub fn read_file(path: &Path, display: &str) -> Result<Vec<u8>, ToolError> {
    read_file_inner(None, path, display)
}

fn read_file_inner(base: Option<&Path>, path: &Path, display: &str) -> Result<Vec<u8>, ToolError> {
    match fs::metadata(path) {
        Ok(metadata) if metadata.is_dir() => {
            return Err(ToolError::new(format!(
                "Path is a directory, not a file: {display}"
            )));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(ToolError::new(missing_path_message(
                base,
                path,
                display,
                "File not found",
            )));
        }
        Err(error) => {
            return Err(ToolError::new(format!("Unable to read {display}: {error}")));
        }
    }
    fs::read(path).map_err(|error| ToolError::new(format!("Unable to read {display}: {error}")))
}

pub fn io_message(error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => "file does not exist".to_string(),
        io::ErrorKind::PermissionDenied => "access denied".to_string(),
        _ => error.to_string(),
    }
}

/// Persist a captured output stream, returning the path used for spill files.
pub fn tool_output_dir() -> PathBuf {
    std::env::temp_dir().join("opencode").join("tool-output")
}

pub fn output_file(extension: &str) -> PathBuf {
    let dir = tool_output_dir();
    let _ = fs::create_dir_all(&dir);
    dir.join(format!(
        "tool_{:012x}{extension}",
        unique() & 0xffff_ffff_ffff
    ))
}

pub fn count_lines(path: &Path) -> io::Result<usize> {
    use std::io::Read;
    let mut file = File::open(path)?;
    let mut buffer = vec![0u8; 64 * 1024];
    let mut newlines = 0usize;
    let mut last = None;
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        newlines += buffer[..read]
            .iter()
            .fold(0usize, |count, byte| count + usize::from(*byte == b'\n'));
        last = Some(buffer[read - 1]);
    }
    Ok(newlines + usize::from(last.is_some() && last != Some(b'\n')))
}
