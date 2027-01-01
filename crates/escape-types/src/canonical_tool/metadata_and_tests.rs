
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
