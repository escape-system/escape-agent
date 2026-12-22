use std::path::Path;
use std::sync::Arc;

use escape_tools::ToolContext;
use escape_types::MessageId;
use escape_types::message::StructuredError;
use serde_json::Value;

use crate::runtime::{CancelToken, Runtime, ToolHookDecision, ToolHookEvent, ToolHookOutcome};
use crate::turn::permissions::{authorize_tool_call, emit_policy_denied, policy_failure_outcome};
use crate::turn::types::{AuthFailure, PendingToolCall, ResolvedTurn, ToolOutcome};

use super::super::StripStartContext;
use super::super::outcome::{auth_outcome, metadata_map, tool_content_with_limit};
use super::post_edit::maybe_attach_post_edit_intelligence;
use super::shell_config::build_shell_run_config;
use super::verification::record_tree_verification_for_tool;

#[allow(clippy::too_many_lines)]
pub(in crate::turn::tools) async fn run_tool(
    runtime: Runtime,
    turn: ResolvedTurn,
    message_id: MessageId,
    call: PendingToolCall,
    cancel: Arc<CancelToken>,
    strip_ctx: StripStartContext,
) -> ToolOutcome {
    if let Some(expectation) = &call.expectation {
        tracing::debug!(
            tool = %call.name,
            why = %expectation.why,
            expect_seconds = expectation.expect_seconds,
            "tool expectation"
        );
    }
    if let Some(error) = call.invalid.clone() {
        return ToolOutcome::Failed {
            index: call.index,
            input: call.input,
            error,
            content: None,
            metadata: None,
            executed: false,
        };
    }

    runtime.ensure_tool_mission(turn.info.id.as_ref()).await;

    // Single PDP: sandbox protected artifact -> capability profile ->
    // agent/builtin/session rules -> Complex side-effect -> shell guard -> Ask.
    if let Err(rejection) = authorize_tool_call(&runtime, &turn, &message_id, &call, &cancel).await
    {
        let crate::turn::types::AuthorizationFailure { failure, policy } = rejection;
        match failure {
            AuthFailure::Cancelled => return auth_outcome(AuthFailure::Cancelled, call),
            AuthFailure::Denied(error) => {
                if let Some(denial) = policy {
                    emit_policy_denied(
                        &runtime,
                        turn.info.id.as_ref(),
                        &turn.directory,
                        Some(message_id.as_ref()),
                        Some(&call.id),
                        &call.name,
                        &denial,
                    )
                    .await;
                    return policy_failure_outcome(call, &error.kind, &denial, false);
                }
                return auth_outcome(AuthFailure::Denied(error), call);
            }
        }
    }

    let Some(tool) = turn.registry.get(&call.name).cloned() else {
        return ToolOutcome::Failed {
            index: call.index,
            input: call.input,
            error: StructuredError::new(
                "ToolNotFoundError",
                format!("Tool {:?} is not registered.", call.name),
            ),
            content: None,
            metadata: None,
            executed: false,
        };
    };

    let plugin_hooks = runtime.plugin_hooks();
    let hook_event = ToolHookEvent {
        session_id: turn.info.id.to_string(),
        tool_call_id: call.id.clone(),
        tool_name: call.name.clone(),
        working_dir: turn.directory.clone(),
        input: Value::Object(call.input.clone()),
    };
    if let Some(hooks) = plugin_hooks.as_deref()
        && let ToolHookDecision::Block { reason } =
            hooks.before_tool_execute(hook_event.clone()).await
    {
        return ToolOutcome::Failed {
            index: call.index,
            input: call.input,
            error: StructuredError::new("PluginHookBlockedError", reason),
            content: None,
            metadata: None,
            executed: false,
        };
    }

    if let Some(engine) = runtime.observer().as_deref()
        && let Some(strip) = crate::observer::flight_strip(
            &strip_ctx.root_id,
            turn.info.id.as_ref(),
            &turn.agent_id,
            strip_ctx.depth,
            &call,
        )
    {
        strip_ctx
            .open
            .lock()
            .expect("open strips")
            .push(call.id.clone());
        engine.observe_start(strip);
    }

    let tool_token = cancel.token.child_token();
    let _tool_cancel = runtime.register_tool_cancel(
        &call.id,
        turn.info.id.as_ref(),
        &call.name,
        tool_token.clone(),
    );

    let context = ToolContext {
        session_id: turn.info.id.to_string(),
        directory: Path::new(&turn.directory).to_path_buf(),
        cwd: Path::new(&turn.directory).to_path_buf(),
        cancel: Some(tool_token.clone()),
        whole_read: turn.heavy_mode,
    };
    let input = Value::Object(call.input.clone());
    crate::snapshot::capture_before_tool(
        &runtime,
        turn.info.id.as_ref(),
        message_id.as_ref(),
        &call.name,
        &call.id,
        &input,
        &turn.directory,
    )
    .await;
    let shell_cfg = build_shell_run_config(&runtime, &turn);
    let started_at = std::time::Instant::now();

    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return ToolOutcome::Cancelled,
        () = tool_token.cancelled() => {
            if cancel.is_cancelled() {
                return ToolOutcome::Cancelled;
            }
            let message = format!(
                "Tool call {:?} ({}) was cancelled by observer repair.",
                call.id, call.name
            );
            if let Some(hooks) = plugin_hooks.as_deref() {
                let duration_ms =
                    u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
                hooks
                    .after_tool_execute(
                        hook_event,
                        ToolHookOutcome {
                            ok: false,
                            output: None,
                            error: Some(message.clone()),
                            duration_ms,
                        },
                    )
                    .await;
            }
            return ToolOutcome::Failed {
                index: call.index,
                input: call.input,
                error: StructuredError::new("ToolCancelledError", message),
                content: None,
                metadata: None,
                executed: true,
            };
        }
        result = escape_tools::shell::with_shell_config(
            shell_cfg,
            escape_tools::code_map::with_semantic_oracle(
                runtime.semantic_oracle(),
                escape_tools::key_health::with_key_health_source(
                    Some(runtime.key_health_source()),
                    tool.execute(&context, input),
                ),
            ),
        ) => result,
    };
    let duration_ms = u64::try_from(started_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    // A cancel that lands after the tool future already resolved must not
    // rewrite a produced success into a cancellation: the side effects of an
    // `Ok` result already happened. Only an `Err` that raced the cancel is
    // reported as cancelled; success always wins.
    if cancelled_after_completion(
        result.is_err(),
        tool_token.is_cancelled(),
        cancel.is_cancelled(),
    ) {
        let message = format!(
            "Tool call {:?} ({}) was cancelled by observer repair.",
            call.id, call.name
        );
        if let Some(hooks) = plugin_hooks.as_deref() {
            hooks
                .after_tool_execute(
                    hook_event,
                    ToolHookOutcome {
                        ok: false,
                        output: None,
                        error: Some(message.clone()),
                        duration_ms,
                    },
                )
                .await;
        }
        return ToolOutcome::Failed {
            index: call.index,
            input: call.input,
            error: StructuredError::new("ToolCancelledError", message),
            content: None,
            metadata: None,
            executed: true,
        };
    }
    match result {
        Ok(result) => {
            let whole_read_result = call.name == "read"
                && (turn.heavy_mode
                    || result
                        .metadata
                        .as_ref()
                        .and_then(|meta| meta.get("whole"))
                        .and_then(Value::as_bool)
                        == Some(true));
            let inline_limit = if whole_read_result {
                Some(heavy_inline_limit(
                    turn.context_window,
                    turn.tool_output.max_bytes,
                ))
            } else if matches!(call.name.as_str(), "subagent" | "box_read") {
                Some(turn.tool_output.max_bytes.unwrap_or(48_000).max(96_000))
            } else {
                turn.tool_output.max_bytes
            };
            let (mut tool_parts, mut tool_metadata) =
                tool_content_with_limit(&result, &turn.directory, &call.id, inline_limit);
            if call.name == "shell"
                && tool_metadata
                    .as_ref()
                    .and_then(|meta| meta.get("sandboxFallback"))
                    .and_then(Value::as_bool)
                    == Some(true)
            {
                tracing::warn!(
                    session = %context.session_id,
                    "shell sandbox mode `auto` fell back to unsandboxed execution (bwrap unavailable)"
                );
            }
            maybe_attach_post_edit_intelligence(
                &runtime,
                &turn.directory,
                &call.name,
                &call.input,
                &mut tool_parts,
                &mut tool_metadata,
                &context.session_id,
                Some(&call.id),
            )
            .await;
            record_tree_verification_for_tool(
                &runtime,
                &context.session_id,
                &call.name,
                &call.input,
                tool_metadata.as_ref(),
            )
            .await;
            if let Some(hooks) = plugin_hooks.as_deref() {
                let output = tool_parts_text(&tool_parts);
                hooks
                    .after_tool_execute(
                        hook_event,
                        ToolHookOutcome {
                            ok: true,
                            output,
                            error: None,
                            duration_ms,
                        },
                    )
                    .await;
            }
            ToolOutcome::Completed {
                index: call.index,
                input: call.input,
                content: tool_parts,
                metadata: tool_metadata,
                executed: true,
            }
        }
        Err(error) => {
            if let Some(hooks) = plugin_hooks.as_deref() {
                let hook_error = escape_tools::sandbox::redact_sensitive_output(&error.message)
                    .unwrap_or_else(|| error.message.clone());
                hooks
                    .after_tool_execute(
                        hook_event,
                        ToolHookOutcome {
                            ok: false,
                            output: None,
                            error: Some(hook_error),
                            duration_ms,
                        },
                    )
                    .await;
            }
            ToolOutcome::Failed {
                index: call.index,
                input: call.input,
                error: StructuredError::new("ToolError", error.message),
                content: None,
                metadata: metadata_map(error.metadata.as_ref()),
                executed: true,
            }
        }
    }
}

fn tool_parts_text(parts: &[escape_types::message::ToolContent]) -> Option<String> {
    let mut joined = String::new();
    for part in parts {
        if let escape_types::message::ToolContent::Text { text } = part {
            if !joined.is_empty() {
                joined.push('\n');
            }
            joined.push_str(text);
        }
    }
    (!joined.is_empty()).then_some(joined)
}

fn heavy_inline_limit(context_window: u64, configured_max: Option<usize>) -> usize {
    let from_ctx = usize::try_from(context_window.saturating_mul(3) / 2).unwrap_or(1_500_000);
    let floor = configured_max
        .filter(|v| *v > 0)
        .unwrap_or(256_000)
        .max(256_000);
    from_ctx.clamp(floor, 1_500_000)
}

/// True when a cancel raced a tool future that already resolved.
///
/// Only an `Err` result may be rewritten as a cancellation: a produced `Ok`
/// already performed its side effects, so it is never reported as cancelled.
/// The `tokio::select!` cancelled arm stays the sole cancel reporter for calls
/// that never produced a result.
fn cancelled_after_completion(
    result_is_err: bool,
    tool_cancelled: bool,
    turn_cancelled: bool,
) -> bool {
    result_is_err && tool_cancelled && !turn_cancelled
}

#[cfg(test)]
mod tests {
    use super::cancelled_after_completion;

    /// A completed `Ok` tool result must never be rewritten as cancelled, even
    /// when the per-call token was cancelled in the microseconds after the
    /// future resolved: its side effects already happened.
    #[test]
    fn a_completed_ok_result_is_never_converted_to_cancelled() {
        assert!(!cancelled_after_completion(false, true, false));
        assert!(!cancelled_after_completion(false, false, false));
    }

    /// An `Err` that raced an observer cancel is still reported as cancelled.
    #[test]
    fn an_error_that_raced_a_cancel_is_reported_as_cancelled() {
        assert!(cancelled_after_completion(true, true, false));
    }

    /// A whole-turn cancel keeps `ToolOutcome::Cancelled` from the select arm;
    /// the post-completion guard never re-labels it.
    #[test]
    fn a_turn_cancel_is_not_reported_as_observer_repair() {
        assert!(!cancelled_after_completion(true, true, true));
    }

    #[test]
    fn pre_tool_use_secret_guard_blocks_protected_credential_artifacts() {
        let mut read_input = serde_json::Map::new();
        read_input.insert(
            "path".to_owned(),
            serde_json::Value::String(
                "/root/.config/escape-agent/antigravity-accounts.json".into(),
            ),
        );
        assert!(escape_tools::sandbox::pre_tool_use_secret_guard("read", &read_input).is_err());

        let mut shell_input = serde_json::Map::new();
        shell_input.insert(
            "command".to_owned(),
            serde_json::Value::String("sqlite3 ~/.local/share/escape-agent/escape.db".into()),
        );
        assert!(escape_tools::sandbox::pre_tool_use_secret_guard("shell", &shell_input).is_err());

        let mut ok_input = serde_json::Map::new();
        ok_input.insert(
            "path".to_owned(),
            serde_json::Value::String("/root/escape-agent/src/lib.rs".into()),
        );
        assert!(escape_tools::sandbox::pre_tool_use_secret_guard("read", &ok_input).is_ok());
    }
}
