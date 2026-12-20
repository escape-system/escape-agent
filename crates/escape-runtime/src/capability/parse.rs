//! Parses tool-call arguments into required capability intents (paths, shell
//! segments/wrappers/nested commands, git read vs write, `patch/symbol_edit`
//! targets, verification classification, network/deploy).

use escape_types::CapabilityAction;
use serde_json::{Map, Value};

use super::actions::normalize_tool_name;
use super::types::CapabilityIntent;

fn trimmed<'a>(input: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    input
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

fn path_intent(action: CapabilityAction, raw: &str) -> CapabilityIntent {
    CapabilityIntent::new(action, raw.to_owned(), Some(raw.to_owned()), None)
}

fn command_intent(action: CapabilityAction, resource: impl Into<String>) -> CapabilityIntent {
    let resource = resource.into();
    let command = Some(resource.clone());
    CapabilityIntent::new(action, resource, None, command)
}

fn job_commands(input: &Map<String, Value>) -> Vec<String> {
    let action = trimmed(input, "action");
    let mut commands = Vec::new();
    if matches!(action, Some("queue" | "schedule" | "merge"))
        && let Some(command) = trimmed(input, "command")
    {
        commands.push(command.to_owned());
    }
    if action == Some("merge")
        && let Some(sep) = trimmed(input, "separator")
    {
        let non_trivial = sep
            .chars()
            .any(|c| !c.is_whitespace() && !matches!(c, '&' | '|' | ';'));
        if non_trivial {
            commands.push(format!("echo ok {sep} echo ok"));
        }
    }
    if action == Some("split")
        && let Some(items) = input.get("commands").and_then(Value::as_array)
    {
        for item in items.iter().filter_map(Value::as_str) {
            let command = item.trim();
            if !command.is_empty() {
                commands.push(command.to_owned());
            }
        }
    }
    commands
}

/// Derives all capability intents required by one tool call.
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn parse_tool_intents(
    tool: &str,
    input: &Map<String, Value>,
    directory: &str,
) -> Vec<CapabilityIntent> {
    let tool = normalize_tool_name(tool);
    match tool {
        "read" => vec![path_intent(
            CapabilityAction::FsRead,
            trimmed(input, "path").unwrap_or(directory),
        )],
        "grep" | "glob" => vec![path_intent(
            CapabilityAction::FsSearch,
            trimmed(input, "path").unwrap_or(directory),
        )],
        "code_intel" => {
            let action = if trimmed(input, "operation") == Some("git") {
                CapabilityAction::GitRead
            } else {
                CapabilityAction::FsRead
            };
            let mut intents = Vec::new();
            if let Some(path) = trimmed(input, "path") {
                intents.push(path_intent(action, path));
            }
            for key in ["files", "paths"] {
                if let Some(items) = input.get(key).and_then(Value::as_array) {
                    for item in items.iter().filter_map(Value::as_str) {
                        let item = item.trim();
                        if !item.is_empty() {
                            intents.push(path_intent(action, item));
                        }
                    }
                }
            }
            if intents.is_empty() {
                let resource = trimmed(input, "url")
                    .or_else(|| trimmed(input, "query"))
                    .unwrap_or(directory);
                intents.push(CapabilityIntent::new(
                    action,
                    resource.to_owned(),
                    Some(resource.to_owned()),
                    None,
                ));
            }
            intents
        }
        "write" | "edit" => vec![path_intent(
            CapabilityAction::FsWrite,
            trimmed(input, "path").unwrap_or(directory),
        )],
        "patch" => {
            let targets = trimmed(input, "patchText")
                .map(escape_tools::capability::patch_target_paths)
                .unwrap_or_default();
            if targets.is_empty() {
                vec![path_intent(CapabilityAction::FsWrite, directory)]
            } else {
                targets
                    .into_iter()
                    .map(|target| path_intent(CapabilityAction::FsWrite, &target))
                    .collect()
            }
        }
        "symbol_edit" => {
            let value = Value::Object(input.clone());
            let action = if crate::snapshot::is_symbol_edit_preview(&value) {
                CapabilityAction::FsRead
            } else {
                CapabilityAction::FsWrite
            };
            let mut targets = escape_tools::capability::symbol_edit_target_paths(&value);
            if targets.is_empty() {
                targets.push(directory.to_owned());
            }
            targets
                .into_iter()
                .map(|target| path_intent(action, &target))
                .collect()
        }
        "skill" | "skill_lint" => {
            let raw = trimmed(input, "path").unwrap_or(trimmed(input, "id").unwrap_or(directory));
            vec![path_intent(CapabilityAction::FsRead, raw)]
        }
        "skill_write" => {
            let raw = trimmed(input, "path").unwrap_or(
                trimmed(input, "name")
                    .or_else(|| trimmed(input, "id"))
                    .unwrap_or(directory),
            );
            vec![path_intent(CapabilityAction::FsWrite, raw)]
        }
        "shell" => trimmed(input, "command")
            .map_or_else(Vec::new, |command| parse_shell_intents(command, directory)),
        "lane" => trimmed(input, "command")
            .map_or_else(Vec::new, |command| parse_shell_intents(command, directory)),
        "job" => {
            if trimmed(input, "action") == Some("deploy") {
                return vec![CapabilityIntent::new(
                    CapabilityAction::Deploy,
                    "deploy",
                    None,
                    None,
                )];
            }
            job_commands(input)
                .into_iter()
                .flat_map(|command| parse_shell_intents(&command, directory))
                .collect()
        }
        "subagent" => vec![CapabilityIntent::new(
            CapabilityAction::Delegate,
            trimmed(input, "agent").unwrap_or("*"),
            None,
            None,
        )],
        "webfetch" | "websearch" => {
            let resource = trimmed(input, "url")
                .or_else(|| trimmed(input, "query"))
                .unwrap_or("*");
            vec![CommandLike::network(resource)]
        }
        "box_list" | "box_read" | "box_search" | "box_write" | "box_edit" | "box_meta"
        | "box_delete" | "goal_set" | "goal_update" | "goal_complete" | "goal_status"
        | "automation_create" | "automation_list" | "automation_pause" | "automation_resume"
        | "automation_delete" | "talk" | "session_write" | "roster" | "digest" | "key_health"
        | "todowrite" | "compact_context" => Vec::new(),
        other => vec![CapabilityIntent::new(
            CapabilityAction::ProcessExec,
            other.to_owned(),
            None,
            Some(other.to_owned()),
        )],
    }
}

struct CommandLike;

impl CommandLike {
    fn network(resource: &str) -> CapabilityIntent {
        CapabilityIntent::new(
            CapabilityAction::Network,
            resource.to_owned(),
            None,
            Some(resource.to_owned()),
        )
    }
}

fn push_unique(intents: &mut Vec<CapabilityIntent>, intent: CapabilityIntent) {
    if !intents.contains(&intent) {
        intents.push(intent);
    }
}

/// Parses one shell command string into capability intents, classifying
/// verification, git read vs write, file read/write, network and process
/// execution through wrappers/nested payloads.
#[must_use]
pub fn parse_shell_intents(command: &str, _directory: &str) -> Vec<CapabilityIntent> {
    let trimmed_command = command.trim();
    if trimmed_command.is_empty() {
        return Vec::new();
    }
    let parsed = escape_tools::capability::parse_shell_command(trimmed_command);
    let mut intents = Vec::new();
    for (index, segment) in parsed.segments.iter().enumerate() {
        let segment_text = segment.text.trim();
        if segment_text.is_empty() {
            continue;
        }
        if crate::turn::verify::is_verification_command(segment_text) {
            push_unique(
                &mut intents,
                CapabilityIntent::new(
                    CapabilityAction::Verify,
                    segment_text.to_owned(),
                    None,
                    Some(segment_text.to_owned()),
                ),
            );
            continue;
        }
        let invocations: Vec<&escape_tools::capability::ShellInvocation> = parsed
            .invocations
            .iter()
            .filter(|inv| inv.outer_segment == index)
            .collect();
        if invocations.is_empty() {
            push_unique(
                &mut intents,
                command_intent(CapabilityAction::ProcessExec, segment_text),
            );
            continue;
        }
        for inv in invocations {
            let raw = if inv.raw.is_empty() {
                segment_text.to_owned()
            } else {
                inv.raw.clone()
            };
            push_invocation_intents(&mut intents, inv, &raw);
        }
    }
    intents
}

fn push_invocation_intents(
    intents: &mut Vec<CapabilityIntent>,
    inv: &escape_tools::capability::ShellInvocation,
    raw: &str,
) {
    let bin = inv.bin.as_str();
    if let Some(kind) = escape_tools::capability::git_subcommand_kind(bin, &inv.args) {
        match kind {
            escape_tools::capability::GitCommandKind::Read => {
                push_unique(intents, command_intent(CapabilityAction::GitRead, raw));
            }
            escape_tools::capability::GitCommandKind::Write => {
                push_write_intent_for_git(intents, inv, raw);
            }
            escape_tools::capability::GitCommandKind::WriteNetwork => {
                push_write_intent_for_git(intents, inv, raw);
                push_unique(intents, command_intent(CapabilityAction::Network, raw));
            }
        }
        return;
    }
    match escape_tools::capability::classify_bin(bin, &inv.args) {
        escape_tools::capability::BinKind::Network => {
            push_unique(intents, command_intent(CapabilityAction::Network, raw));
        }
        escape_tools::capability::BinKind::FileWrite => {
            let write_paths = if inv.path_operands.is_empty() {
                inv.write_operands.clone()
            } else if inv.write_operands.is_empty() {
                inv.path_operands.clone()
            } else {
                inv.path_operands
                    .iter()
                    .chain(inv.write_operands.iter())
                    .cloned()
                    .collect()
            };
            if write_paths.is_empty() {
                push_unique(intents, command_intent(CapabilityAction::FsWrite, raw));
            } else {
                for path in write_paths {
                    push_unique(
                        intents,
                        CapabilityIntent::new(
                            CapabilityAction::FsWrite,
                            path.clone(),
                            Some(path),
                            Some(raw.to_owned()),
                        ),
                    );
                }
            }
        }
        escape_tools::capability::BinKind::FileRead => {
            let search = matches!(
                bin,
                "grep" | "egrep" | "fgrep" | "rg" | "find" | "fd" | "ls" | "tree"
            );
            let action = if search {
                CapabilityAction::FsSearch
            } else {
                CapabilityAction::FsRead
            };
            if inv.path_operands.is_empty() {
                push_unique(intents, command_intent(action, raw));
            } else {
                for path in &inv.path_operands {
                    push_unique(
                        intents,
                        CapabilityIntent::new(
                            action,
                            path.clone(),
                            Some(path.clone()),
                            Some(raw.to_owned()),
                        ),
                    );
                }
            }
            for path in &inv.write_operands {
                push_unique(
                    intents,
                    CapabilityIntent::new(
                        CapabilityAction::FsWrite,
                        path.clone(),
                        Some(path.clone()),
                        Some(raw.to_owned()),
                    ),
                );
            }
        }
        escape_tools::capability::BinKind::ProcessExec => {
            for path in &inv.write_operands {
                push_unique(
                    intents,
                    CapabilityIntent::new(
                        CapabilityAction::FsWrite,
                        path.clone(),
                        Some(path.clone()),
                        Some(raw.to_owned()),
                    ),
                );
            }
            push_unique(intents, command_intent(CapabilityAction::ProcessExec, raw));
        }
    }
}

fn push_write_intent_for_git(
    intents: &mut Vec<CapabilityIntent>,
    inv: &escape_tools::capability::ShellInvocation,
    raw: &str,
) {
    let write_paths = if inv.path_operands.is_empty() {
        inv.write_operands.clone()
    } else {
        inv.path_operands
            .iter()
            .chain(inv.write_operands.iter())
            .cloned()
            .collect()
    };
    if write_paths.is_empty() {
        push_unique(intents, command_intent(CapabilityAction::FsWrite, raw));
    } else {
        for path in write_paths {
            push_unique(
                intents,
                CapabilityIntent::new(
                    CapabilityAction::FsWrite,
                    path.clone(),
                    Some(path),
                    Some(raw.to_owned()),
                ),
            );
        }
    }
}
