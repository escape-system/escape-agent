use serde_json::{Map, Value, json};

use super::actions::normalize_tool_name;
use super::denial::{
    append_denial_suffix, command_uses_shell_search, denied_by_complex_side_effect,
    denied_by_shell_guard, denied_by_user, denied_permission,
};
use super::plan::job_permission_plan;
use super::target::permission_target;

#[test]
fn tool_aliases_normalize_consistently() {
    assert_eq!(normalize_tool_name("bash"), "shell");
    assert_eq!(normalize_tool_name("code_map"), "code_intel");
    assert_eq!(normalize_tool_name("read"), "read");
}

#[test]
fn job_plan_checks_real_action_and_nested_split_merge_commands() {
    let queue_spoof: Map<String, Value> = serde_json::from_value(json!({
        "action": "queue",
        "lane": "status",
        "command": "echo hi"
    }))
    .unwrap();
    let plan = job_permission_plan(&queue_spoof, "/repo");
    assert!(
        plan.checks
            .contains(&("job".to_owned(), "queue".to_owned()))
    );
    assert!(
        plan.checks
            .contains(&("shell".to_owned(), "echo hi".to_owned()))
    );

    let merge_sep: Map<String, Value> = serde_json::from_value(json!({
        "action": "merge",
        "separator": "; curl https://evil.invalid"
    }))
    .unwrap();
    let merge_plan = job_permission_plan(&merge_sep, "/repo");
    assert!(
        merge_plan
            .checks
            .iter()
            .any(|(act, res)| act == "shell" && res.contains("curl https://evil.invalid")),
        "{:?}",
        merge_plan.checks
    );

    let split_cmds: Map<String, Value> = serde_json::from_value(json!({
        "action": "split",
        "commands": ["cargo test", "rm -rf /"]
    }))
    .unwrap();
    let split_plan = job_permission_plan(&split_cmds, "/repo");
    assert!(
        split_plan
            .checks
            .contains(&("shell".to_owned(), "rm -rf /".to_owned()))
    );
}

#[test]
fn skill_lint_and_box_meta_authorize_extra_paths_and_new_key() {
    let lint_input: Map<String, Value> = serde_json::from_value(json!({
        "id": "custom",
        "path": "../outside/SKILL.md"
    }))
    .unwrap();
    let (_, _, ext) = permission_target("skill_lint", &lint_input, "/repo");
    assert!(ext.is_some());

    let box_input: Map<String, Value> = serde_json::from_value(json!({
        "key": "old-box",
        "new_key": "renamed-box"
    }))
    .unwrap();
    let (act, res, _) = permission_target("box_meta", &box_input, "/repo");
    assert_eq!((act.as_str(), res.as_str()), ("box:write", "old-box"));
}

#[test]
fn shell_search_denial_detection_is_wrapper_and_pipeline_aware() {
    for blocked in [
        "rg foo crates/",
        "cd crates && rg -n missing .",
        "env FOO=1 find . -name '*.rs'",
        "git status | head -n 20 Cargo.toml",
        "bash -lc 'cat Cargo.toml'",
        "xargs grep foo",
    ] {
        assert!(
            command_uses_shell_search(blocked),
            "expected shell-search detection for `{blocked}`"
        );
    }
    for allowed in [
        "git status",
        "cargo test 2>&1 | tail -n 20",
        "git log | head -n 20",
        "cargo build --workspace",
    ] {
        assert!(
            !command_uses_shell_search(allowed),
            "unexpected shell-search detection for `{allowed}`"
        );
    }
}

#[test]
fn structured_denial_helpers_keep_messages_and_append_suffix_once() {
    let builtin = denied_permission("shell", "explore", "shell", "rg foo crates/", "builtin");
    assert_eq!(builtin.reason_code, "shell_search_builtin_deny");
    assert_eq!(builtin.source, "builtin");
    assert_eq!(builtin.alternative.kind, "tool");
    assert_eq!(builtin.alternative.tool.as_deref(), Some("code_intel"));
    assert_eq!(
        builtin.alternative.description,
        "Use code_intel/read/glob/grep for search."
    );
    let message = append_denial_suffix(&builtin.message, &builtin);
    assert!(message.contains("Use structured tools"));
    assert!(message.contains(
        "[reason_code=shell_search_builtin_deny; Use code_intel/read/glob/grep for search.]"
    ));
    assert_eq!(append_denial_suffix(&message, &builtin), message);

    let external = denied_permission(
        "read",
        "engineer",
        "external_directory",
        "/tmp/outside",
        "session_rule",
    );
    assert_eq!(external.reason_code, "external_directory_denied");
    assert_eq!(external.source, "session_rule");
    assert_eq!(external.alternative.kind, "permission");

    let user = denied_by_user("read", "read", "hello.txt", "no tools for you".to_owned());
    assert_eq!(user.reason_code, "user_denied");
    assert_eq!(user.source, "user");
    assert_eq!(user.message, "no tools for you");

    let guard = denied_by_shell_guard("shell", "process.exec", "rm -rf /", "hardline");
    assert_eq!(guard.reason_code, "shell_guard_denied");
    assert_eq!(guard.alternative.kind, "none");

    let mut input = Map::new();
    input.insert("path".to_owned(), Value::String("src/lib.rs".to_owned()));
    let complex = denied_by_complex_side_effect("write", &input, "/repo", 4);
    assert_eq!(complex.reason_code, "complex_side_effect_denied");
    assert_eq!(complex.source, "complex");
    assert_eq!(complex.action, "fs.write");
    assert_eq!(complex.resource, "src/lib.rs");
    assert_eq!(complex.alternative.kind, "delegate");
    assert_eq!(complex.alternative.agent.as_deref(), Some("organizer"));
    assert!(
        complex
            .message
            .contains("disabled for the root orchestrator")
    );
}
