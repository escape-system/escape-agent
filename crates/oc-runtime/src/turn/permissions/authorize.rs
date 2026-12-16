use std::path::Path;
use std::sync::Arc;

use oc_config::Effect as ConfigEffect;
use oc_types::MessageId;
use oc_types::message::StructuredError;

use crate::runtime::{CancelToken, PermissionAsk, PermissionDecision, Runtime};
use crate::turn::types::{AuthFailure, PendingToolCall, ResolvedTurn};

use super::actions::normalize_tool_name;
use super::plan::build_permission_plan;

pub(in crate::turn) async fn authorize_tool_call(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    message_id: &MessageId,
    call: &PendingToolCall,
    cancel: &Arc<CancelToken>,
) -> Result<(), AuthFailure> {
    let plan = build_permission_plan(runtime, call, &turn.directory);
    for path in plan.external {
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
    for (action, resource) in plan.checks {
        runtime
            .authorize(
                turn, message_id, &call.name, &call.id, &action, &resource, cancel,
            )
            .await?;
    }
    Ok(())
}

pub(in crate::turn) fn is_auto_allowed(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    call: &PendingToolCall,
) -> bool {
    if call.name == "patch" {
        return false;
    }
    let plan = build_permission_plan(runtime, call, &turn.directory);
    for path in plan.external {
        if runtime.effect(
            &turn.agent_id,
            &turn.session_rules,
            "external_directory",
            &path,
        ) != ConfigEffect::Allow
        {
            return false;
        }
    }
    plan.checks.into_iter().all(|(action, resource)| {
        runtime.action_effect(turn, &action, &resource) == ConfigEffect::Allow
    })
}

fn stricter_effect(left: ConfigEffect, right: ConfigEffect) -> ConfigEffect {
    match (left, right) {
        (ConfigEffect::Deny, _) | (_, ConfigEffect::Deny) => ConfigEffect::Deny,
        (ConfigEffect::Ask, _) | (_, ConfigEffect::Ask) => ConfigEffect::Ask,
        _ => ConfigEffect::Allow,
    }
}

impl Runtime {
    pub(in crate::turn) fn action_effect(
        &self,
        turn: &ResolvedTurn,
        action: &str,
        resource: &str,
    ) -> ConfigEffect {
        let normalized_action = normalize_tool_name(action);
        if normalized_action != "shell" {
            return self.effect(
                &turn.agent_id,
                &turn.session_rules,
                normalized_action,
                resource,
            );
        }
        self.shell_action_effect(turn, resource, 0)
    }

    fn shell_action_effect(
        &self,
        turn: &ResolvedTurn,
        resource: &str,
        depth: usize,
    ) -> ConfigEffect {
        // Data-only heredoc bodies are not commands; evaluate the command skeleton.
        let normalized = crate::turn::verify::strip_inert_heredocs(resource);
        let resource = normalized.as_str();
        let mut effect = self.effect(&turn.agent_id, &turn.session_rules, "shell", resource);
        if depth >= 6 {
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
            for nested in crate::turn::verify::nested_shell_commands(trimmed) {
                seg_effect = stricter_effect(
                    seg_effect,
                    self.shell_action_effect(turn, &nested, depth + 1),
                );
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
