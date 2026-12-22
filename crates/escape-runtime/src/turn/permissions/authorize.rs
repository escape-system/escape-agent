use std::sync::Arc;

use escape_config::Effect as ConfigEffect;
use escape_types::MessageId;
use escape_types::message::StructuredError;

use crate::capability::{self, EffectiveCapabilityProfile, PdpDecision, PolicyContext, RuleView};
use crate::runtime::{CancelToken, PermissionAsk, PermissionDecision, Runtime};
use crate::turn::types::{AuthFailure, AuthorizationFailure, PendingToolCall, ResolvedTurn};

use super::actions::normalize_tool_name;
use super::denial::{
    command_uses_shell_search, denied_by_user, denied_permission, policy_error_kind,
};

pub(in crate::turn) async fn authorize_tool_call(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    message_id: &MessageId,
    call: &PendingToolCall,
    cancel: &Arc<CancelToken>,
) -> Result<(), AuthorizationFailure> {
    let profile =
        capability::load_profile_or_default(runtime, turn.info.id.as_ref(), &turn.agent_id).await;
    let root_tools_mode =
        capability::root_tools_mode_for(runtime, turn.info.id.as_ref(), turn.flags).await;
    let root_restricted = root_tools_mode != escape_config::RootToolsMode::Full;
    let ctx = PolicyContext {
        config: &runtime.inner.config.config,
        directory: &turn.directory,
        agent_id: &turn.agent_id,
        session_rules: &turn.session_rules,
        flags: turn.flags,
        root_restricted,
        root_tools_mode,
        profile: &profile,
    };
    match capability::evaluate_pdp(&ctx, &call.name, &call.input) {
        PdpDecision::Allow => {
            let _ =
                capability::record_egress_telemetry(turn.info.id.as_ref(), &call.name, &call.input);
            Ok(())
        }
        PdpDecision::Deny(denial) => Err(AuthorizationFailure {
            failure: AuthFailure::Denied(StructuredError::new(
                policy_error_kind(&denial.reason_code),
                denial.message.clone(),
            )),
            policy: Some(Box::new(denial)),
        }),
        PdpDecision::Ask { external, checks } => {
            for path in external {
                authorize_one(
                    runtime,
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
            for (action, resource) in checks {
                authorize_one(
                    runtime, turn, message_id, &call.name, &call.id, &action, &resource, cancel,
                )
                .await?;
            }
            let _ =
                capability::record_egress_telemetry(turn.info.id.as_ref(), &call.name, &call.input);
            Ok(())
        }
    }
}

pub(in crate::turn) fn is_auto_allowed(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    call: &PendingToolCall,
) -> bool {
    if call.name == "patch" {
        return false;
    }
    let profile = EffectiveCapabilityProfile::default_for(turn.info.id.as_ref());
    let ctx = PolicyContext {
        config: &runtime.inner.config.config,
        directory: &turn.directory,
        agent_id: &turn.agent_id,
        session_rules: &turn.session_rules,
        flags: turn.flags,
        root_restricted: false,
        root_tools_mode: escape_config::RootToolsMode::Full,
        profile: &profile,
    };
    capability::rules_allow_all(&ctx, &call.name, &call.input)
}

#[allow(clippy::too_many_arguments)]
async fn authorize_one(
    runtime: &Runtime,
    turn: &ResolvedTurn,
    message_id: &MessageId,
    tool: &str,
    call_id: &str,
    action: &str,
    resource: &str,
    cancel: &Arc<CancelToken>,
) -> Result<(), AuthorizationFailure> {
    let view = RuleView::new(
        &runtime.inner.config.config,
        &turn.agent_id,
        &turn.session_rules,
    );
    match view.action_effect(action, resource) {
        ConfigEffect::Allow => Ok(()),
        ConfigEffect::Deny => {
            let mut source = view.denial_source(action, resource);
            if normalize_tool_name(action) == "shell"
                && view.shell_search_policy_denies(resource)
                && command_uses_shell_search(resource)
            {
                source = "builtin";
            }
            let denial = denied_permission(tool, &turn.agent_id, action, resource, source);
            Err(AuthorizationFailure {
                failure: AuthFailure::Denied(StructuredError::new(
                    "PermissionDeniedError",
                    denial.message.clone(),
                )),
                policy: Some(Box::new(denial)),
            })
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
            let _permission_wait = runtime.enter_permission_wait(turn.info.id.as_ref());
            let decision = tokio::select! {
                biased;
                () = cancel.cancelled() => return Err(AuthorizationFailure {
                    failure: AuthFailure::Cancelled,
                    policy: None,
                }),
                decision = runtime.inner.config.permissions.resolve(ask) => decision,
            };
            match decision {
                PermissionDecision::Allow => Ok(()),
                PermissionDecision::Deny { message } => {
                    let denial = denied_by_user(tool, action, resource, message);
                    Err(AuthorizationFailure {
                        failure: AuthFailure::Denied(StructuredError::new(
                            "PermissionDeniedError",
                            denial.message.clone(),
                        )),
                        policy: Some(Box::new(denial)),
                    })
                }
            }
        }
    }
}
