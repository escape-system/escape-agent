//! Shared helpers: argument access, path resolution, BOM handling, atomic
//! writes, line-ending preservation, glob matching and identifiers.

mod fs;
mod path;
mod text;

pub(crate) use fs::walk_threads;
pub use fs::{
    atomic_write, canonicalize_with_ancestor, count_lines, io_message, lock_file, lock_files,
    output_file, read_file, read_file_in, tool_output_dir,
};
pub(crate) use path::is_absolute_for;
#[cfg(test)]
pub(crate) use path::resolve_from_for;
pub use path::{PathGlob, missing_path_message, relative_display, resolve, resolve_from, slash};
pub use text::{
    BOM, decode_bytes, has_bom, join_bom, line_ending, normalize_char, normalize_text, split_bom,
    with_region_endings,
};

/// Windows process-creation flag that suppresses a console window for
/// headless child processes (git, ripwire, taskkill, shell probes).
#[cfg(windows)]
pub(crate) const CREATE_NO_WINDOW: u32 = 0x0800_0000;

/// Apply `CREATE_NO_WINDOW` to a Tokio child command on Windows. No-op
/// elsewhere, so call sites can carry a single `#[cfg(windows)]` line.
#[cfg(windows)]
pub(crate) fn hide_console_tokio(cmd: &mut tokio::process::Command) {
    cmd.creation_flags(CREATE_NO_WINDOW);
}

/// Apply `CREATE_NO_WINDOW` to a std child command on Windows.
#[cfg(windows)]
pub(crate) fn hide_console_std(cmd: &mut std::process::Command) {
    use std::os::windows::process::CommandExt as _;
    cmd.creation_flags(CREATE_NO_WINDOW);
}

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
    let mut cmd = std::process::Command::new(shell);
    #[cfg(windows)]
    hide_console_std(&mut cmd);
    let output = cmd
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

/// Optional string argument that trims whitespace and treats empty/blank strings
/// as `None`, matching [`optional_string`] type-checking for non-string values.
pub fn optional_nonempty_string<'a>(
    input: &'a Value,
    key: &str,
) -> Result<Option<&'a str>, ToolError> {
    match input.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => {
            let trimmed = value.trim();
            Ok((!trimmed.is_empty()).then_some(trimmed))
        }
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

    #[test]
    fn windows_path_classification_handles_drives_and_unc() {
        for absolute in [
            "C:\\repo\\src\\lib.rs",
            "C:/repo/src/lib.rs",
            "c:\\repo",
            "\\\\server\\share\\repo\\file.rs",
            "//server/share/repo/file.rs",
        ] {
            assert!(
                is_absolute_for(absolute, true),
                "{absolute} must be absolute"
            );
        }
        for relative in [
            "src\\lib.rs",
            "\\root-relative\\lib.rs",
            "C:drive-relative\\lib.rs",
            "C:",
            "",
        ] {
            assert!(
                !is_absolute_for(relative, true),
                "{relative} must not be absolute"
            );
        }
        assert!(is_absolute_for("/repo/lib.rs", false));
        assert!(!is_absolute_for("C:\\repo\\lib.rs", false));
        assert!(!is_absolute_for("src/lib.rs", false));
    }

    #[test]
    fn resolve_from_for_keeps_windows_absolute_inputs() {
        let base = Path::new("/base");
        assert_eq!(
            resolve_from_for(base, "C:\\repo\\src\\lib.rs", true),
            PathBuf::from("C:\\repo\\src\\lib.rs")
        );
        assert_eq!(
            resolve_from_for(base, "C:/repo/src/lib.rs", true),
            PathBuf::from("C:/repo/src/lib.rs")
        );
        assert_eq!(
            resolve_from_for(base, "\\\\server\\share\\lib.rs", true),
            PathBuf::from("\\\\server\\share\\lib.rs")
        );
        assert_eq!(
            resolve_from_for(base, "src\\lib.rs", true),
            base.join("src\\lib.rs")
        );
        assert_eq!(
            resolve_from_for(base, "/abs/lib.rs", false),
            PathBuf::from("/abs/lib.rs")
        );
        assert_eq!(
            resolve_from_for(base, "src/lib.rs", false),
            base.join("src/lib.rs")
        );
    }

    #[test]
    fn path_glob_windows_separators_are_normalized_for_windows_only() {
        let windows = PathGlob::new_for_platform("src\\**\\*.rs", true).unwrap();
        assert!(windows.is_match("src\\app\\main.rs"));
        assert!(windows.is_match("src/app/main.rs"));
        assert!(!windows.is_match("other/main.rs"));

        let basename = PathGlob::new_for_platform("*.rs", true).unwrap();
        assert!(basename.is_match("src\\app\\main.rs"));

        let posix = PathGlob::new_for_platform("src\\*.rs", false).unwrap();
        assert!(
            !posix.is_match("src/app.rs"),
            "non-windows patterns keep backslash escape semantics"
        );
    }

    #[test]
    fn optional_nonempty_string_treats_blank_as_none_and_rejects_non_strings() {
        let input = serde_json::json!({
            "empty": "",
            "spaces": "   \t\n ",
            "null_val": null,
            "trimmed": "  hello  ",
            "wrong": 42
        });
        assert_eq!(optional_nonempty_string(&input, "missing").unwrap(), None);
        assert_eq!(optional_nonempty_string(&input, "empty").unwrap(), None);
        assert_eq!(optional_nonempty_string(&input, "spaces").unwrap(), None);
        assert_eq!(optional_nonempty_string(&input, "null_val").unwrap(), None);
        assert_eq!(
            optional_nonempty_string(&input, "trimmed").unwrap(),
            Some("hello")
        );
        let err = optional_nonempty_string(&input, "wrong").unwrap_err();
        assert!(err.message.contains("must be a string"), "{}", err.message);
    }
}
