//! Shared helpers: argument access, path resolution, BOM handling, atomic
//! writes, line-ending preservation, glob matching and identifiers.

mod fs;
mod path;
mod text;

pub use fs::{
    atomic_write, canonicalize_with_ancestor, count_lines, io_message, lock_file, lock_files,
    output_file, read_file, read_file_in, tool_output_dir,
};
pub use path::{PathGlob, missing_path_message, relative_display, resolve, resolve_from, slash};
pub use text::{
    BOM, decode_bytes, has_bom, join_bom, line_ending, normalize_char, normalize_text, split_bom,
    with_region_endings,
};

use std::collections::HashMap;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::Value;

use crate::ToolError;

pub(crate) static COUNTER: AtomicU64 = AtomicU64::new(0);

/// Process-unique monotonically increasing value used for temp/output names.
pub fn unique() -> u64 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_nanos()).unwrap_or(u64::MAX)
        });
    nanos
        .wrapping_mul(1_000_003)
        .wrapping_add(COUNTER.fetch_add(1, Ordering::Relaxed))
}

/// Saturating `u64` to `usize` conversion for model-provided limits.
pub fn to_usize(value: u64) -> usize {
    usize::try_from(value).unwrap_or(usize::MAX)
}

/// Whether `shell` accepts `-o pipefail`, which makes a pipeline report the
/// last non-zero segment instead of the last segment's status.
///
/// bash, zsh and ksh support it. A POSIX `sh` may or may not: dash 0.5.12 does,
/// but POSIX does not require it and a shell built without it (for example a
/// stripped-down `ash`) may reject the option. The shell binary is therefore
/// probed once and the answer cached per path, so a shell that does not
/// understand the option keeps last-segment semantics instead of failing to
/// start. The probe runs a fixed string, never user input, and only inspects
/// whether the option was accepted.
pub fn shell_supports_pipefail(shell: &Path) -> bool {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, bool>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(known) = cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(shell)
    {
        return *known;
    }
    let supported = probe_pipefail(shell);
    cache
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .insert(shell.to_path_buf(), supported);
    supported
}

fn probe_pipefail(shell: &Path) -> bool {
    let output = std::process::Command::new(shell)
        .args(["-o", "pipefail", "-c", "printf ok"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output();
    match output {
        Ok(output) => output.status.success() && output.stdout == b"ok",
        Err(_) => false,
    }
}

pub fn required_string(input: &Value, key: &str) -> Result<String, ToolError> {
    match input.get(key) {
        Some(Value::String(value)) => Ok(value.clone()),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be a string"
        ))),
        None => Err(ToolError::new(format!(
            "Invalid arguments: missing required argument `{key}`"
        ))),
    }
}

pub fn optional_string(input: &Value, key: &str) -> Result<Option<String>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be a string"
        ))),
    }
}

pub fn optional_bool(input: &Value, key: &str) -> Result<Option<bool>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be a boolean"
        ))),
    }
}

pub fn optional_u64(input: &Value, key: &str) -> Result<Option<u64>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number.as_u64().map(Some).ok_or_else(|| {
            ToolError::new(format!(
                "Invalid arguments: `{key}` must be a non-negative integer"
            ))
        }),
        Some(_) => Err(ToolError::new(format!(
            "Invalid arguments: `{key}` must be a non-negative integer"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn region_endings_preserve_crlf() {
        assert_eq!(with_region_endings("a\r\nb", "c\nd", "\n"), "c\r\nd");
        assert_eq!(with_region_endings("a\nb", "c\nd", "\r\n"), "c\nd");
    }

    #[test]
    fn glob_basename_semantics() {
        let matcher = PathGlob::new("*.ts").unwrap();
        assert!(matcher.is_match("src/app.ts"));
        assert!(!matcher.is_match("src/app.rs"));
        let matcher = PathGlob::new("src/*.ts").unwrap();
        assert!(matcher.is_match("src/app.ts"));
        assert!(!matcher.is_match("src/deep/app.ts"));
    }
}
