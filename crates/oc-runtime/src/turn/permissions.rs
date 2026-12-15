use std::path::Path;
use std::sync::Arc;

use oc_config::Effect as ConfigEffect;
use oc_types::MessageId;
use oc_types::message::StructuredError;
use serde_json::{Map, Value};

use crate::runtime::{CancelToken, PermissionAsk, PermissionDecision, Runtime};

use super::types::{AuthFailure, PendingToolCall, ResolvedTurn};

/// Authorize one dispatched tool call.
///
/// `patch` is special-cased because its input carries paths only inside the
/// patch text; [`authorize_patch`] checks every target. Every other tool uses
/// the single `permission_target` resource.
pub(super) async fn authorize_tool_call(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    message_id: &MessageId,
    call: &PendingToolCall,
    cancel: &Arc<CancelToken>,
) -> Result<(), AuthFailure> {
    if call.name == "patch" {
        return authorize_patch(runtime, turn, message_id, call, cancel).await;
    }
    let (action, resource, external) = permission_target(&call.name, &call.input, &turn.directory);
    if let Some(path) = external {
        runtime
            .authorize(
                turn,
                message_id,
                &call.name,
                &call.id,
                "external_directory",
                &path,
                cancel,
            )
            .await?;
    }
    runtime
        .authorize(
            turn, message_id, &call.name, &call.id, &action, &resource, cancel,
        )
        .await
}

/// Authorize every path a `patch` call touches.
///
/// `oc-tools` parses the patch envelope (the tool rejects invalid text before
/// applying anything), so this sees the same Add/Delete/Update/Move paths the
/// tool will write. Each target is checked as `edit` with the same
/// normalization and `external_directory` rule used by `write`/`edit`.
pub(super) async fn authorize_patch(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    message_id: &MessageId,
    call: &PendingToolCall,
    cancel: &Arc<CancelToken>,
) -> Result<(), AuthFailure> {
    let patch_text = call
        .input
        .get("patchText")
        .and_then(Value::as_str)
        .unwrap_or_default();
    for target in oc_tools::patch::patch_targets(patch_text) {
        let path = normalize_path(&turn.directory, &target);
        if !inside(&turn.directory, &path) {
            runtime
                .authorize(
                    turn,
                    message_id,
                    &call.name,
                    &call.id,
                    "external_directory",
                    &path,
                    cancel,
                )
                .await?;
        }
        runtime
            .authorize(
                turn, message_id, &call.name, &call.id, "edit", &path, cancel,
            )
            .await?;
    }
    Ok(())
}

pub(super) fn is_auto_allowed(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    call: &PendingToolCall,
) -> bool {
    if call.name == "patch" {
        return false;
    }
    let (action, resource, external) = permission_target(&call.name, &call.input, &turn.directory);
    if let Some(path) = external
        && runtime.effect(
            &turn.agent_id,
            &turn.session_rules,
            "external_directory",
            &path,
        ) != ConfigEffect::Allow
    {
        return false;
    }
    runtime.action_effect(turn, &action, &resource) == ConfigEffect::Allow
}

fn stricter_effect(left: ConfigEffect, right: ConfigEffect) -> ConfigEffect {
    match (left, right) {
        (ConfigEffect::Deny, _) | (_, ConfigEffect::Deny) => ConfigEffect::Deny,
        (ConfigEffect::Ask, _) | (_, ConfigEffect::Ask) => ConfigEffect::Ask,
        _ => ConfigEffect::Allow,
    }
}

impl Runtime {
    pub(super) fn action_effect(
        &self,
        turn: &ResolvedTurn,
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let mut effect = self.effect(&turn.agent_id, &turn.session_rules, action, resource);
        if action != "shell" {
            return effect;
        }
        let mut prev_pipeline_ok = true;
        for segment in crate::turn::verify::split_shell_pipeline_segments(resource) {
            let trimmed = segment.text.trim();
            if trimmed.is_empty() {
                continue;
            }
            if segment.piped_from_prev
                && prev_pipeline_ok
                && crate::turn::verify::is_piped_stream_shaper(trimmed)
            {
                continue;
            }
            let mut seg_effect = self.effect(&turn.agent_id, &turn.session_rules, "shell", trimmed);
            let tokens = crate::turn::verify::tokenize_shell(trimmed);
            let start = crate::turn::verify::strip_command_wrappers(&tokens);
            if start < tokens.len() {
                let tail = &tokens[start..];
                if start > 0 {
                    let unwrapped = tail.join(" ");
                    seg_effect = stricter_effect(
                        seg_effect,
                        self.effect(&turn.agent_id, &turn.session_rules, "shell", &unwrapped),
                    );
                }
                if let Some(bin) = Path::new(&tail[0]).file_name().and_then(|n| n.to_str())
                    && bin != tail[0]
                {
                    let mut normalized = Vec::with_capacity(tail.len());
                    normalized.push(bin.to_owned());
                    normalized.extend(tail[1..].iter().cloned());
                    seg_effect = stricter_effect(
                        seg_effect,
                        self.effect(
                            &turn.agent_id,
                            &turn.session_rules,
                            "shell",
                            &normalized.join(" "),
                        ),
                    );
                }
            }
            prev_pipeline_ok = seg_effect == ConfigEffect::Allow;
            effect = stricter_effect(effect, seg_effect);
        }
        effect
    }

    #[allow(clippy::too_many_arguments)]
    async fn authorize(
        &self,
        turn: &ResolvedTurn,
        message_id: &MessageId,
        tool: &str,
        call_id: &str,
        action: &str,
        resource: &str,
        cancel: &Arc<CancelToken>,
    ) -> Result<(), AuthFailure> {
        match self.action_effect(turn, action, resource) {
            ConfigEffect::Allow => Ok(()),
            ConfigEffect::Deny => {
                let hint = if action == "shell"
                    && matches!(turn.agent_id.as_str(), "explore" | "heavy")
                {
                    " Use structured tools (`read`, `glob`, `grep`, `code_intel`; pass `no_ignore: true` to `grep`/`glob` for gitignored paths like `node_modules`) instead of shell file/search commands (use `code_intel(operation=\"git\")` for read-only git checks)."
                } else {
                    ""
                };
                Err(AuthFailure::Denied(StructuredError::new(
                    "PermissionDeniedError",
                    format!("Permission denied for {action} on {resource}.{hint}"),
                )))
            }
            ConfigEffect::Ask => {
                let ask = PermissionAsk {
                    session_id: turn.info.id.to_string(),
                    message_id: message_id.to_string(),
                    tool_call_id: call_id.to_owned(),
                    tool: tool.to_owned(),
                    action: action.to_owned(),
                    resources: vec![resource.to_owned()],
                    message: Some(format!("Allow {action} on {resource}?")),
                };
                let _permission_wait = self.enter_permission_wait(turn.info.id.as_ref());
                let decision = tokio::select! {
                    biased;
                    () = cancel.cancelled() => return Err(AuthFailure::Cancelled),
                    decision = self.inner.config.permissions.resolve(ask) => decision,
                };
                match decision {
                    PermissionDecision::Allow => Ok(()),
                    PermissionDecision::Deny { message } => {
                        let message = if message.trim().is_empty() {
                            format!("Permission denied for {action} on {resource}.")
                        } else {
                            message
                        };
                        Err(AuthFailure::Denied(StructuredError::new(
                            "PermissionDeniedError",
                            message,
                        )))
                    }
                }
            }
        }
    }
}

/// Maps a runtime tool name to the coarse permission rule category (`edit`, `subagent`, `read`, `job`, ...).
#[must_use]
pub fn tool_action(name: &str) -> &str {
    match name {
        "write" | "edit" | "patch" | "symbol_edit" => "edit",
        "subagent" => "subagent",
        "talk" | "session_write" | "roster" | "digest" => "read",
        "goal_set" | "goal_update" | "goal_complete" | "goal_status" => "goal",
        "skill" | "skill_lint" => "skill",
        "skill_write" => "skill:write",
        "box_list" | "box_read" | "box_search" => "box:read",
        "box_write" | "box_edit" | "box_meta" | "box_delete" => "box:write",
        "compact_context" => "compaction",
        "job" | "lane" => "job",
        other => other,
    }
}

pub(super) fn permission_target(
    tool: &str,
    input: &Map<String, Value>,
    directory: &str,
) -> (String, String, Option<String>) {
    let action = tool_action(tool).to_owned();
    match tool {
        "read" | "write" | "edit" | "patch" | "glob" | "grep" => {
            let raw = input
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or(directory);
            let path = normalize_path(directory, raw);
            let external = (!inside(directory, &path)).then(|| path.clone());
            (action, path, external)
        }
        "symbol_edit" => {
            let input_val = Value::Object(input.clone());
            let effective_action = if crate::snapshot::is_symbol_edit_preview(&input_val) {
                "read".to_owned()
            } else {
                action
            };
            let raw = crate::snapshot::symbol_edit_target_path(&input_val)
                .unwrap_or_else(|| directory.to_owned());
            let path = normalize_path(directory, &raw);
            let external = (!inside(directory, &path)).then(|| path.clone());
            (effective_action, path, external)
        }
        "shell" => {
            let command = input
                .get("command")
                .and_then(Value::as_str)
                .unwrap_or_default();
            (action, command.to_owned(), None)
        }
        "subagent" => {
            let agent = input.get("agent").and_then(Value::as_str).unwrap_or("*");
            (action, agent.to_owned(), None)
        }
        "talk" => {
            let to = input.get("to").and_then(Value::as_str).unwrap_or("*");
            (action, to.to_owned(), None)
        }
        "session_write" | "digest" => {
            let session = input
                .get("session_id")
                .and_then(Value::as_str)
                .unwrap_or("*");
            (action, session.to_owned(), None)
        }
        "skill" | "skill_write" | "skill_lint" => {
            let id = input.get("id").and_then(Value::as_str).unwrap_or("*");
            (action, id.to_owned(), None)
        }
        "job" | "lane" => {
            if let Some(command) = input
                .get("command")
                .and_then(Value::as_str)
                .filter(|c| !c.trim().is_empty())
                && matches!(
                    input.get("action").and_then(Value::as_str),
                    Some("queue" | "schedule" | "merge")
                )
            {
                ("shell".to_owned(), command.to_owned(), None)
            } else {
                let resource = input
                    .get("lane")
                    .or_else(|| input.get("action"))
                    .and_then(Value::as_str)
                    .unwrap_or("*");
                (action, resource.to_owned(), None)
            }
        }
        "goal_set" | "goal_update" | "goal_complete" | "goal_status" => {
            (action, "*".to_owned(), None)
        }
        "box_list" | "box_read" | "box_search" | "box_write" | "box_edit" | "box_meta"
        | "box_delete" => {
            let key = input.get("key").and_then(Value::as_str).unwrap_or("*");
            (action, key.to_owned(), None)
        }
        "compact_context" => (action, "*".to_owned(), None),
        _ => {
            let resource = input
                .get("path")
                .or_else(|| input.get("url"))
                .or_else(|| input.get("query"))
                .and_then(Value::as_str)
                .unwrap_or("*");
            (action, resource.to_owned(), None)
        }
    }
}

fn normalize_path(directory: &str, raw: &str) -> String {
    let path = Path::new(raw);
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        Path::new(directory).join(path)
    };
    let mut normalized = std::path::PathBuf::new();
    for component in joined.components() {
        match component {
            std::path::Component::CurDir => {}
            std::path::Component::ParentDir => {
                normalized.pop();
            }
            other => normalized.push(other.as_os_str()),
        }
    }
    normalized.to_string_lossy().into_owned()
}

pub(super) fn inside(directory: &str, path: &str) -> bool {
    #[cfg(windows)]
    let (base, path) = (
        directory.replace('\\', "/").to_lowercase(),
        path.replace('\\', "/").to_lowercase(),
    );
    #[cfg(not(windows))]
    let (base, path) = (directory.replace('\\', "/"), path.replace('\\', "/"));
    path == base || path.starts_with(&format!("{base}/"))
}
