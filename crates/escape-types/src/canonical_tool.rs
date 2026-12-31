//! Canonical OpenCode-compatible tool taxonomy and vendor tool normalization.
//!
//! External runtime agents (`agy`, Claude Code, Codex, Gemini CLI, GitHub Copilot,
//! Kiro, Goose, and ACP Registry agents) emit vendor-specific tool names and input
//! keys (`run_command`, `view_file`, `replace_file_content`, `Bash`, `Read`, `Edit`,
//! `CommandLine`, `AbsolutePath`, `TargetContent`, ...).
//!
//! Every runtime agent passes through [`normalize_vendor_tool_call`] so transcripts,
//! SSE events, permission summaries, and the UI speak one typed canonical language
//! while keeping the original raw tool name under `native.tool` for audit/debugging.

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// Strongly-typed canonical tool family matching `OpenCode`'s tool UI contracts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CanonicalToolKind {
    Read,
    Write,
    Edit,
    Patch,
    Shell,
    List,
    Glob,
    Grep,
    WebFetch,
    WebSearch,
    Subagent,
    Question,
    Skill,
    TodoWrite,
    Execute,
    CodeIntel,
    SymbolEdit,
    Lsp,
    Other,
}

impl CanonicalToolKind {
    /// Canonical `OpenCode` wire tool name (returns `None` only for [`Self::Other`]).
    #[must_use]
    pub const fn canonical_name(self) -> Option<&'static str> {
        match self {
            Self::Read => Some("read"),
            Self::Write => Some("write"),
            Self::Edit => Some("edit"),
            Self::Patch => Some("patch"),
            Self::Shell => Some("shell"),
            Self::List => Some("list"),
            Self::Glob => Some("glob"),
            Self::Grep => Some("grep"),
            Self::WebFetch => Some("webfetch"),
            Self::WebSearch => Some("websearch"),
            Self::Subagent => Some("subagent"),
            Self::Question => Some("question"),
            Self::Skill => Some("skill"),
            Self::TodoWrite => Some("todowrite"),
            Self::Execute => Some("execute"),
            Self::CodeIntel => Some("code_intel"),
            Self::SymbolEdit => Some("symbol_edit"),
            Self::Lsp => Some("lsp"),
            Self::Other => None,
        }
    }

    /// True for read-only inspection/search tools.
    #[must_use]
    pub const fn is_read_only(self) -> bool {
        matches!(
            self,
            Self::Read | Self::List | Self::Glob | Self::Grep | Self::CodeIntel | Self::Lsp
        )
    }

    /// True for tools that mutate files on disk.
    #[must_use]
    pub const fn is_mutating(self) -> bool {
        matches!(
            self,
            Self::Write | Self::Edit | Self::Patch | Self::SymbolEdit
        )
    }

    /// True for shell/command execution tools.
    #[must_use]
    pub const fn is_exec(self) -> bool {
        matches!(self, Self::Shell | Self::Execute)
    }

    /// Maps any vendor tool name (and optional ACP coarse `kind`) to its canonical family.
    #[must_use]
    pub fn classify(raw_name: Option<&str>, acp_kind: Option<&str>) -> Self {
        if let Some(name) = raw_name.map(str::trim).filter(|s| !s.is_empty()) {
            let normalized = name.to_ascii_lowercase().replace('-', "_");
            let from_name = classify_normalized_name(&normalized);
            if from_name != Self::Other {
                return from_name;
            }
        }
        match acp_kind
            .map(str::trim)
            .map(str::to_ascii_lowercase)
            .as_deref()
        {
            Some("read") => Self::Read,
            Some("edit" | "delete" | "move") => Self::Edit,
            Some("execute") => Self::Shell,
            Some("search") => Self::Grep,
            Some("fetch") => Self::WebFetch,
            _ => Self::Other,
        }
    }
}

fn classify_normalized_name(name: &str) -> CanonicalToolKind {
    match name {
        // Read
        "read" | "read_file" | "view_file" | "client_view_file" | "open_file" | "cat_file"
        | "view_file_outline" | "view_code_item" | "read_resource" | "fs_read"
        | "fs_read_text_file" => CanonicalToolKind::Read,
        // Write
        "write" | "write_file" | "write_to_file" | "client_write_file" | "create_file"
        | "new_file" | "fs_write" | "fs_write_text_file" => CanonicalToolKind::Write,
        // Edit
        "edit"
        | "edit_file"
        | "client_edit_file"
        | "replace_file_content"
        | "multi_replace_file_content"
        | "multi_edit"
        | "multiedit"
        | "str_replace"
        | "str_replace_editor"
        | "str_replace_based_edit_tool"
        | "apply_diff"
        | "modify_file"
        | "notebookedit"
        | "notebook_edit"
        | "delete_file"
        | "move_file"
        | "rename_file" => CanonicalToolKind::Edit,
        // Patch
        "patch" | "apply_patch" => CanonicalToolKind::Patch,
        // Shell / command execution
        "shell" | "bash" | "sh" | "zsh" | "powershell" | "pwsh" | "cmd" | "run_command"
        | "execute_command" | "run_shell_command" | "shell_command" | "terminal"
        | "command_status" | "send_command_input" | "read_terminal" | "manage_terminal" => {
            CanonicalToolKind::Shell
        }
        // Execute (code mode)
        "execute" | "code_execution" | "run_code" => CanonicalToolKind::Execute,
        // List directory
        "list" | "ls" | "list_dir" | "list_directory" | "list_files" => CanonicalToolKind::List,
        // Glob / file search
        "glob" | "glob_files" | "find_by_name" | "find_files" | "search_files" => {
            CanonicalToolKind::Glob
        }
        // Grep / content search
        "grep" | "grep_search" | "search_content" | "ripgrep" | "rg" | "text_search" => {
            CanonicalToolKind::Grep
        }
        // Web fetch
        "webfetch" | "web_fetch" | "read_url_content" | "fetch_url" | "http_fetch" | "browser" => {
            CanonicalToolKind::WebFetch
        }
        // Web search
        "websearch" | "web_search" | "search_web" | "internet_search" => {
            CanonicalToolKind::WebSearch
        }
        // Subagent / delegation
        "subagent" | "task" | "invoke_subagent" | "spawn_agent" | "agent" | "delegate" => {
            CanonicalToolKind::Subagent
        }
        // Interactive user question
        "question" | "ask_question" | "ask_user_question" | "askuserquestion"
        | "request_user_input" => CanonicalToolKind::Question,
        // Skills
        "skill" | "load_skill" | "use_skill" => CanonicalToolKind::Skill,
        // Todo tracking
        "todowrite" | "todo_write" | "manage_todo_list" | "update_plan" => {
            CanonicalToolKind::TodoWrite
        }
        // Escape Agent native structural tools
        "code_intel" | "code_map" => CanonicalToolKind::CodeIntel,
        "symbol_edit" => CanonicalToolKind::SymbolEdit,
        "lsp" => CanonicalToolKind::Lsp,
        _ => {
            if name.starts_with("interaction_") {
                CanonicalToolKind::Question
            } else {
                CanonicalToolKind::Other
            }
        }
    }
}

/// Output of [`normalize_vendor_tool_call`].
#[derive(Debug, Clone, PartialEq)]
pub struct NormalizedToolCall {
    pub kind: CanonicalToolKind,
    /// Canonical tool name when recognized, else the trimmed raw tool name.
    pub name: String,
    /// Original vendor tool name (for `native.tool` audit metadata).
    pub raw_name: Option<String>,
    /// Canonicalized input payload matching `OpenCode` tool schemas.
    pub input: Option<Value>,
}

/// Normalizes a vendor/ACP tool call into Escape Agent's canonical `OpenCode` contract.
#[must_use]
pub fn normalize_vendor_tool_call(
    raw_name: Option<&str>,
    acp_kind: Option<&str>,
    raw_input: Option<&Value>,
    title: Option<&str>,
) -> NormalizedToolCall {
    let trimmed_raw = raw_name
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let mut kind = CanonicalToolKind::classify(trimmed_raw.as_deref(), acp_kind);
    if kind == CanonicalToolKind::Other
        && let Some(t) = title.map(str::trim).filter(|s| !s.is_empty())
    {
        kind = classify_from_title(t);
    }
    let name = kind
        .canonical_name()
        .map(str::to_owned)
        .or_else(|| trimmed_raw.clone())
        .or_else(|| {
            title
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "tool".to_owned());
    let input = normalize_tool_input(kind, raw_input);
    NormalizedToolCall {
        kind,
        name,
        raw_name: trimmed_raw,
        input,
    }
}

fn classify_from_title(title: &str) -> CanonicalToolKind {
    let lower = title.to_ascii_lowercase();
    let first_token = lower.split_whitespace().next().unwrap_or_default();
    let from_token = classify_normalized_name(first_token);
    if from_token != CanonicalToolKind::Other {
        return from_token;
    }
    if lower.starts_with("replace file") || lower.starts_with("edit file") {
        CanonicalToolKind::Edit
    } else if lower.starts_with("write to file")
        || lower.starts_with("write file")
        || lower.starts_with("create file")
    {
        CanonicalToolKind::Write
    } else if lower.starts_with("read file") || lower.starts_with("view file") {
        CanonicalToolKind::Read
    } else if lower.starts_with("run shell")
        || lower.starts_with("run command")
        || lower.starts_with("execute command")
    {
        CanonicalToolKind::Shell
    } else if lower.starts_with("list dir") || lower.starts_with("list files") {
        CanonicalToolKind::List
    } else if lower.starts_with("find file") || lower.starts_with("glob ") {
        CanonicalToolKind::Glob
    } else if lower.starts_with("grep ") || lower.starts_with("search content") {
        CanonicalToolKind::Grep
    } else {
        CanonicalToolKind::Other
    }
}

/// Normalizes vendor tool arguments into `OpenCode`'s canonical input keys without
/// discarding unrecognized extra fields.
#[must_use]
pub fn normalize_tool_input(kind: CanonicalToolKind, raw_input: Option<&Value>) -> Option<Value> {
    let raw = raw_input?;
    let Some(obj) = raw.as_object() else {
        return Some(raw.clone());
    };
    let mut out = obj.clone();
    match kind {
        CanonicalToolKind::Read => normalize_read_input(&mut out),
        CanonicalToolKind::Write => {
            alias_string(
                &mut out,
                "path",
                &[
                    "TargetFile",
                    "target_file",
                    "AbsolutePath",
                    "file_path",
                    "filePath",
                    "FilePath",
                ],
            );
            alias_string(
                &mut out,
                "content",
                &[
                    "CodeContent",
                    "code_content",
                    "file_text",
                    "contents",
                    "text",
                ],
            );
        }
        CanonicalToolKind::Edit => normalize_edit_input(&mut out),
        CanonicalToolKind::Shell => {
            alias_string(
                &mut out,
                "command",
                &["CommandLine", "command_line", "cmd", "script"],
            );
            alias_string(
                &mut out,
                "description",
                &["toolSummary", "tool_summary", "title", "summary"],
            );
            alias_string(&mut out, "workdir", &["Cwd", "cwd", "workingDirectory"]);
        }
        CanonicalToolKind::List => {
            alias_string(
                &mut out,
                "path",
                &[
                    "DirectoryPath",
                    "directory_path",
                    "SearchDirectory",
                    "directory",
                    "dir",
                ],
            );
        }
        CanonicalToolKind::Glob => {
            alias_string(&mut out, "pattern", &["Pattern", "glob", "Query", "query"]);
            alias_string(
                &mut out,
                "path",
                &[
                    "SearchDirectory",
                    "search_directory",
                    "search_path",
                    "DirectoryPath",
                    "directory",
                ],
            );
        }
        CanonicalToolKind::Grep => {
            alias_string(
                &mut out,
                "pattern",
                &["Query", "query", "Pattern", "regex", "search"],
            );
            alias_string(
                &mut out,
                "path",
                &[
                    "SearchPath",
                    "search_path",
                    "SearchDirectory",
                    "DirectoryPath",
                    "directory",
                ],
            );
            if !out.contains_key("include") {
                if let Some(s) = out.get("Includes").and_then(Value::as_str) {
                    out.insert("include".to_owned(), Value::String(s.to_owned()));
                } else if let Some(arr) = out.get("Includes").and_then(Value::as_array) {
                    let joined: Vec<&str> = arr.iter().filter_map(Value::as_str).collect();
                    if !joined.is_empty() {
                        out.insert("include".to_owned(), Value::String(joined.join(",")));
                    }
                }
            }
        }
        CanonicalToolKind::WebFetch => {
            alias_string(&mut out, "url", &["Url", "uri"]);
        }
        CanonicalToolKind::WebSearch => {
            alias_string(&mut out, "query", &["Query", "search", "pattern"]);
        }
        CanonicalToolKind::Subagent => {
            alias_string(
                &mut out,
                "description",
                &["Role", "role", "toolSummary", "title"],
            );
            alias_string(
                &mut out,
                "agent",
                &["TypeName", "type_name", "subagent_type"],
            );
            alias_string(&mut out, "prompt", &["Prompt"]);
        }
        CanonicalToolKind::Skill => {
            alias_string(&mut out, "name", &["id", "skill", "skill_id"]);
        }
        _ => {}
    }
    Some(Value::Object(out))
}

fn normalize_read_input(out: &mut Map<String, Value>) {
    alias_string(
        out,
        "path",
        &[
            "AbsolutePath",
            "FilePath",
            "file_path",
            "TargetFile",
            "target_file",
            "filePath",
            "absolute_path",
        ],
    );
    alias_number(out, "offset", &["StartLine", "start_line"]);
    if !out.contains_key("limit") {
        if let Some(limit) = pick_number(out, &["Limit"]) {
            out.insert("limit".to_owned(), Value::from(limit));
        } else if let Some(end_line) = pick_number(out, &["EndLine", "end_line"]) {
            let start = pick_number(out, &["offset", "StartLine", "start_line"]).unwrap_or(1);
            let computed = end_line.saturating_sub(start).saturating_add(1).max(1);
            out.insert("limit".to_owned(), Value::from(computed));
        }
    }
}

fn normalize_edit_input(out: &mut Map<String, Value>) {
    alias_string(
        out,
        "path",
        &[
            "TargetFile",
            "target_file",
            "AbsolutePath",
            "file_path",
            "filePath",
            "FilePath",
        ],
    );
    alias_string(
        out,
        "oldString",
        &["TargetContent", "target_content", "old_string", "old_str"],
    );
    alias_string(
        out,
        "newString",
        &[
            "ReplacementContent",
            "replacement_content",
            "new_string",
            "new_str",
        ],
    );
    if (!out.contains_key("oldString") || !out.contains_key("newString"))
        && let Some((old, new)) = out
            .get("ReplacementChunks")
            .or_else(|| out.get("replacement_chunks"))
            .and_then(Value::as_array)
            .and_then(|arr| arr.first())
            .and_then(Value::as_object)
            .map(|first| {
                (
                    first
                        .get("TargetContent")
                        .or_else(|| first.get("old_string"))
                        .cloned(),
                    first
                        .get("ReplacementContent")
                        .or_else(|| first.get("new_string"))
                        .cloned(),
                )
            })
    {
        if !out.contains_key("oldString")
            && let Some(old) = old
        {
            out.insert("oldString".to_owned(), old);
        }
        if !out.contains_key("newString")
            && let Some(new) = new
        {
            out.insert("newString".to_owned(), new);
        }
    }
}

/// Normalizes vendor execution metadata (such as `exitCode`/`exit_code` -> `exit`)
/// onto `OpenCode`'s canonical tool metadata keys.
#[must_use]
pub fn normalize_tool_metadata(
    kind: CanonicalToolKind,
    metadata: Option<Map<String, Value>>,
    raw_output: Option<&Value>,
) -> Option<Map<String, Value>> {
    let mut out = metadata.unwrap_or_default();
    if kind == CanonicalToolKind::Shell && !out.contains_key("exit") {
        let exit = pick_i64(
            &out,
            &["exitCode", "exit_code", "returnCode", "return_code"],
        )
        .or_else(|| {
            raw_output.and_then(Value::as_object).and_then(|obj| {
                pick_i64(
                    obj,
                    &["exit", "exitCode", "exit_code", "returnCode", "return_code"],
                )
            })
        });
        if let Some(code) = exit {
            out.insert("exit".to_owned(), Value::from(code));
        }
    }
    (!out.is_empty()).then_some(out)
}

fn alias_string(map: &mut Map<String, Value>, target: &str, aliases: &[&str]) {
    if map
        .get(target)
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return;
    }
    for alias in aliases {
        if let Some(val) = map.get(*alias).and_then(Value::as_str)
            && !val.is_empty()
        {
            map.insert(target.to_owned(), Value::String(val.to_owned()));
            return;
        }
    }
}

fn alias_number(map: &mut Map<String, Value>, target: &str, aliases: &[&str]) {
    if map.get(target).is_some_and(Value::is_number) {
        return;
    }
    if let Some(n) = pick_number(map, aliases) {
        map.insert(target.to_owned(), Value::from(n));
    }
}

fn pick_number(map: &Map<String, Value>, keys: &[&str]) -> Option<u64> {
    for key in keys {
        if let Some(n) = map.get(*key).and_then(Value::as_u64) {
            return Some(n);
        }
    }
    None
}

fn pick_i64(map: &Map<String, Value>, keys: &[&str]) -> Option<i64> {
    for key in keys {
        if let Some(n) = map.get(*key).and_then(Value::as_i64) {
            return Some(n);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn classifies_vendor_tool_names_to_canonical_opencode_families() {
        for (raw, expected) in [
            ("run_command", CanonicalToolKind::Shell),
            ("Bash", CanonicalToolKind::Shell),
            ("terminal", CanonicalToolKind::Shell),
            ("command_status", CanonicalToolKind::Shell),
            ("view_file", CanonicalToolKind::Read),
            ("client_view_file", CanonicalToolKind::Read),
            ("Read", CanonicalToolKind::Read),
            ("write_to_file", CanonicalToolKind::Write),
            ("Write", CanonicalToolKind::Write),
            ("replace_file_content", CanonicalToolKind::Edit),
            ("multi_replace_file_content", CanonicalToolKind::Edit),
            ("Edit", CanonicalToolKind::Edit),
            ("MultiEdit", CanonicalToolKind::Edit),
            ("apply_patch", CanonicalToolKind::Patch),
            ("list_dir", CanonicalToolKind::List),
            ("LS", CanonicalToolKind::List),
            ("find_by_name", CanonicalToolKind::Glob),
            ("Glob", CanonicalToolKind::Glob),
            ("grep_search", CanonicalToolKind::Grep),
            ("Grep", CanonicalToolKind::Grep),
            ("read_url_content", CanonicalToolKind::WebFetch),
            ("search_web", CanonicalToolKind::WebSearch),
            ("ask_question", CanonicalToolKind::Question),
            ("interaction_form", CanonicalToolKind::Question),
            ("invoke_subagent", CanonicalToolKind::Subagent),
            ("Task", CanonicalToolKind::Subagent),
            ("load_skill", CanonicalToolKind::Skill),
            ("TodoWrite", CanonicalToolKind::TodoWrite),
            ("code_map", CanonicalToolKind::CodeIntel),
            ("custom_mcp_tool", CanonicalToolKind::Other),
        ] {
            assert_eq!(
                CanonicalToolKind::classify(Some(raw), None),
                expected,
                "raw={raw}"
            );
        }
        assert_eq!(
            CanonicalToolKind::classify(Some("opaque_name"), Some("execute")),
            CanonicalToolKind::Shell
        );
    }

    #[test]
    fn normalizes_vendor_tool_inputs_and_preserves_raw_name() {
        let shell = normalize_vendor_tool_call(
            Some("run_command"),
            Some("execute"),
            Some(&json!({"CommandLine": "cargo test", "toolSummary": "Run tests", "Cwd": "/repo"})),
            None,
        );
        assert_eq!(shell.name, "shell");
        assert_eq!(shell.raw_name.as_deref(), Some("run_command"));
        let input = shell.input.expect("input");
        assert_eq!(input["command"], "cargo test");
        assert_eq!(input["description"], "Run tests");
        assert_eq!(input["workdir"], "/repo");

        let read = normalize_vendor_tool_call(
            Some("view_file"),
            Some("read"),
            Some(&json!({"AbsolutePath": "/repo/src/lib.rs", "StartLine": 10, "EndLine": 25})),
            None,
        );
        assert_eq!(read.name, "read");
        let input = read.input.expect("input");
        assert_eq!(input["path"], "/repo/src/lib.rs");
        assert_eq!(input["offset"], 10);
        assert_eq!(input["limit"], 16);

        let edit = normalize_vendor_tool_call(
            Some("replace_file_content"),
            Some("edit"),
            Some(&json!({
                "TargetFile": "/repo/a.rs",
                "TargetContent": "old",
                "ReplacementContent": "new"
            })),
            None,
        );
        assert_eq!(edit.name, "edit");
        let input = edit.input.expect("input");
        assert_eq!(input["path"], "/repo/a.rs");
        assert_eq!(input["oldString"], "old");
        assert_eq!(input["newString"], "new");

        let write = normalize_vendor_tool_call(
            Some("write_to_file"),
            None,
            Some(&json!({"TargetFile": "/repo/b.rs", "CodeContent": "fn main() {}"})),
            None,
        );
        assert_eq!(write.name, "write");
        assert_eq!(write.input.unwrap()["content"], "fn main() {}");

        let meta = normalize_tool_metadata(
            CanonicalToolKind::Shell,
            None,
            Some(&json!({"exitCode": 2})),
        )
        .expect("metadata");
        assert_eq!(meta["exit"], 2);
    }

    #[test]
    fn preserves_unknown_tool_name_verbatim() {
        let call = normalize_vendor_tool_call(
            Some("my_custom_mcp_tool"),
            None,
            Some(&json!({"foo": "bar"})),
            None,
        );
        assert_eq!(call.kind, CanonicalToolKind::Other);
        assert_eq!(call.name, "my_custom_mcp_tool");
        assert_eq!(call.input.unwrap()["foo"], "bar");
    }
}
