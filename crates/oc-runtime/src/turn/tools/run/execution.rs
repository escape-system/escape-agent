use std::path::Path;
use std::sync::Arc;

use oc_tools::ToolContext;
use oc_types::MessageId;
use oc_types::message::StructuredError;
use serde_json::Value;

use crate::runtime::{CancelToken, Runtime};
use crate::turn::permissions::{
    authorize_tool_call, denied_by_complex_side_effect, emit_policy_denied, policy_failure_outcome,
    shell_guard_denial,
};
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

    if crate::turn::session::is_root_restricted_tool_for(&call.name, turn.flags)
        && !turn.tool_names.iter().any(|name| name == &call.name)
    {
        let denial = denied_by_complex_side_effect(
            &call.name,
            &call.input,
            &turn.directory,
            turn.flags.complex.level,
        );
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
        return policy_failure_outcome(call, "ComplexModePolicyError", &denial, false);
    }

    // Deterministic `pre_tool_use` secret-exfiltration policy gate (never
    // delegated to model instructions).
    if let Err(denial) =
        oc_tools::sandbox::pre_tool_use_secret_guard_denial(&call.name, &call.input)
    {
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
        return policy_failure_outcome(call, "PolicyGuardError", &denial, false);
    }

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

    if let Some(denial) = shell_guard_denial(&call.name, &call.input) {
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
        return policy_failure_outcome(call, "PolicyGuardError", &denial, false);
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

    let result = tokio::select! {
        biased;
        () = cancel.cancelled() => return ToolOutcome::Cancelled,
        () = tool_token.cancelled() => {
            if cancel.is_cancelled() {
                return ToolOutcome::Cancelled;
            }
            return ToolOutcome::Failed {
                index: call.index,
                input: call.input,
                error: StructuredError::new(
                    "ToolCancelledError",
                    format!(
                        "Tool call {:?} ({}) was cancelled by observer repair.",
                        call.id, call.name
                    ),
                ),
                content: None,
                metadata: None,
                executed: true,
            };
        }
        result = oc_tools::shell::with_shell_config(
            shell_cfg,
            oc_tools::code_map::with_semantic_oracle(
                runtime.semantic_oracle(),
                oc_tools::key_health::with_key_health_source(
                    Some(runtime.key_health_source()),
                    tool.execute(&context, input),
                ),
            ),
        ) => result,
    };
    // A cancel that lands after the tool future already resolved must not
    // rewrite a produced success into a cancellation: the side effects of an
    // `Ok` result already happened. Only an `Err` that raced the cancel is
    // reported as cancelled; success always wins.
    if cancelled_after_completion(
        result.is_err(),
        tool_token.is_cancelled(),
        cancel.is_cancelled(),
    ) {
        return ToolOutcome::Failed {
            index: call.index,
            input: call.input,
            error: StructuredError::new(
                "ToolCancelledError",
                format!(
                    "Tool call {:?} ({}) was cancelled by observer repair.",
                    call.id, call.name
                ),
            ),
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
            ToolOutcome::Completed {
                index: call.index,
                input: call.input,
                content: tool_parts,
                metadata: tool_metadata,
                executed: true,
            }
        }
        Err(error) => ToolOutcome::Failed {
            index: call.index,
            input: call.input,
            error: StructuredError::new("ToolError", error.message),
            content: None,
            metadata: metadata_map(error.metadata.as_ref()),
            executed: true,
        },
    }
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
            serde_json::Value::String("/root/.config/opencode/antigravity-accounts.json".into()),
        );
        assert!(oc_tools::sandbox::pre_tool_use_secret_guard("read", &read_input).is_err());

        let mut shell_input = serde_json::Map::new();
        shell_input.insert(
            "command".to_owned(),
            serde_json::Value::String("sqlite3 ~/.local/share/escape-agent/escape.db".into()),
        );
        assert!(oc_tools::sandbox::pre_tool_use_secret_guard("shell", &shell_input).is_err());

        let mut ok_input = serde_json::Map::new();
        ok_input.insert(
            "path".to_owned(),
            serde_json::Value::String("/root/escape-agent/src/lib.rs".into()),
        );
        assert!(oc_tools::sandbox::pre_tool_use_secret_guard("read", &ok_input).is_ok());
    }
}
