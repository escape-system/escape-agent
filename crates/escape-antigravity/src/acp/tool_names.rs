//! Single source of truth for ACP native tool classification keys and kinds.
//!
//! Delegates tool family classification to [`escape_types::CanonicalToolKind`]
//! so `escape-antigravity` never maintains a duplicate vendor alias table.
//! Shared between client-side permission policy evaluation and notification
//! payload normalization so field lists never drift across modules.

use escape_types::CanonicalToolKind;
use serde_json::Value;

/// Coarse ACP tool kinds considered read-only when `read_only_direct_tools` is active.
pub const READ_ONLY_TOOL_KINDS: &[&str] = &["read", "search", "think", "fetch"];

/// Raw input keys carrying a file/directory read path.
pub const READ_PATH_KEYS: &[&str] = &[
    "AbsolutePath",
    "absolute_path",
    "Path",
    "File",
    "DirectoryPath",
];

/// Raw input keys carrying an edit target file path.
pub const EDIT_PATH_KEYS: &[&str] = &[
    "TargetFile",
    "target_file",
    "AbsolutePath",
    "absolute_path",
    "Path",
];

/// Raw input keys carrying a shell command string.
pub const COMMAND_INPUT_KEYS: &[&str] = &["CommandLine", "command_line", "commandLine", "command"];

/// Raw output keys carrying an echoed shell command string.
pub const COMMAND_OUTPUT_KEYS: &[&str] = &["commandLine", "command_line"];

/// Raw input keys indicating a mutating edit or shell execution payload.
pub const MUTATING_OR_EXEC_RAW_KEYS: &[&str] = &[
    "CommandLine",
    "command_line",
    "commandLine",
    "command",
    "TargetFile",
    "target_file",
    "TargetContent",
    "ReplacementContent",
    "CodeMarkdown",
    "CodeChunks",
    "PatchText",
    "patchText",
];

/// Returns `true` when ACP coarse `kind` is read-only according to
/// [`CanonicalToolKind::classify`] (plus ACP's side-effect-free `think` and
/// read-only `fetch` kinds).
#[must_use]
pub fn is_read_only_tool_kind(kind: Option<&str>) -> bool {
    let Some(raw) = kind.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let canonical = CanonicalToolKind::classify(None, Some(raw));
    canonical.is_read_only()
        || canonical == CanonicalToolKind::WebFetch
        || raw.eq_ignore_ascii_case("think")
}

/// Returns `true` when a tool call (name, ACP coarse kind, and raw input) is
/// safe under `read_only_direct_tools` policy.
///
/// Classifies through [`CanonicalToolKind::classify`] first so a vendor tool
/// name such as `run_command` or `replace_file_content` is always rejected
/// even if an ACP adapter labels it with a benign `kind`.
#[must_use]
pub fn is_read_only_tool_call(
    raw_name: Option<&str>,
    acp_kind: Option<&str>,
    raw_input: Option<&Value>,
) -> bool {
    if has_mutating_or_exec_input(raw_input) {
        return false;
    }
    let canonical = CanonicalToolKind::classify(raw_name, acp_kind);
    if canonical.is_mutating() || canonical.is_exec() {
        return false;
    }
    canonical.is_read_only()
        || canonical == CanonicalToolKind::WebFetch
        || acp_kind
            .map(str::trim)
            .is_some_and(|k| k.eq_ignore_ascii_case("think"))
}

/// Returns `true` when [`CanonicalToolKind::classify`] recognizes the tool call
/// as a file mutation (`write`/`edit`/`patch`/`symbol_edit`).
#[must_use]
pub fn is_mutating_tool_call(raw_name: Option<&str>, acp_kind: Option<&str>) -> bool {
    CanonicalToolKind::classify(raw_name, acp_kind).is_mutating()
}

/// Returns `true` when `raw_input` is an object containing any key in
/// [`MUTATING_OR_EXEC_RAW_KEYS`].
#[must_use]
pub fn has_mutating_or_exec_input(raw_input: Option<&Value>) -> bool {
    raw_input.and_then(Value::as_object).is_some_and(|raw| {
        MUTATING_OR_EXEC_RAW_KEYS
            .iter()
            .any(|key| raw.contains_key(*key))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_read_only_kinds_and_mutating_raw_inputs() {
        assert!(is_read_only_tool_kind(Some("read")));
        assert!(is_read_only_tool_kind(Some("search")));
        assert!(is_read_only_tool_kind(Some("think")));
        assert!(is_read_only_tool_kind(Some("fetch")));
        assert!(is_read_only_tool_kind(Some("READ")));
        assert!(!is_read_only_tool_kind(Some("edit")));
        assert!(!is_read_only_tool_kind(Some("execute")));
        assert!(!is_read_only_tool_kind(None));

        let cmd = json!({ "CommandLine": "ls" });
        let edit = json!({ "PatchText": "*** Begin Patch" });
        let read = json!({ "AbsolutePath": "/tmp/a.rs" });
        assert!(has_mutating_or_exec_input(Some(&cmd)));
        assert!(has_mutating_or_exec_input(Some(&edit)));
        assert!(!has_mutating_or_exec_input(Some(&read)));
        assert!(!has_mutating_or_exec_input(None));

        // Canonical name classification catches vendor names even without or despite coarse kind.
        assert!(is_read_only_tool_call(Some("view_file"), None, Some(&read)));
        assert!(!is_read_only_tool_call(
            Some("run_command"),
            Some("read"),
            Some(&read)
        ));
        assert!(!is_read_only_tool_call(
            Some("replace_file_content"),
            Some("read"),
            Some(&read)
        ));
        assert!(is_mutating_tool_call(Some("replace_file_content"), None));
        assert!(is_mutating_tool_call(None, Some("edit")));
        assert!(!is_mutating_tool_call(Some("view_file"), Some("read")));
    }
}
