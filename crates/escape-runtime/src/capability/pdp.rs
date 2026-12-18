//! Single Policy Decision Point (PDP) for tool calls, shell/lane commands,
//! MCP bridge calls, job enqueue and ACP permission requests.
//!
//! Precedence (`docs/34-mission-runtime.md` §5.2.2):
//! sandbox protected artifact -> capability profile missing (non-core) ->
//! agent/builtin/session rules last-match-wins -> Complex side-effect
//! restriction -> shell guard -> Ask / saved rule / user decision.

use escape_config::Effect as ConfigEffect;
use serde_json::{Map, Value};

use super::denial::{
    capability_denial, denied_by_complex_orchestrator_tool, denied_by_complex_side_effect,
    denied_permission, shell_guard_denial,
};
use super::parse::parse_tool_intents;
use super::plan::build_permission_plan;
use super::rules::RuleView;
use super::types::{PdpDecision, PolicyContext};

/// Evaluates one tool call through the single PDP.
pub(crate) fn evaluate_pdp(
    ctx: &PolicyContext,
    tool: &str,
    input: &Map<String, Value>,
) -> PdpDecision {
    if let Err(denial) = escape_tools::sandbox::pre_tool_use_secret_guard_denial(tool, input) {
        return PdpDecision::Deny(denial);
    }
    let intents = parse_tool_intents(tool, input, ctx.directory);
    for intent in &intents {
        if let Err(reason) = ctx.profile.check_intent(ctx.directory, intent) {
            return PdpDecision::Deny(capability_denial(tool, intent, &reason));
        }
    }
    let rules = RuleView::new(ctx.config, ctx.agent_id, ctx.session_rules);
    let plan = build_permission_plan(ctx.config, tool, input, ctx.directory);
    let mut external_asks = Vec::new();
    for path in &plan.external {
        match rules.effect("external_directory", path) {
            ConfigEffect::Allow => {}
            ConfigEffect::Deny => {
                let source = rules.denial_source("external_directory", path);
                return PdpDecision::Deny(denied_permission(
                    tool,
                    ctx.agent_id,
                    "external_directory",
                    path,
                    source,
                ));
            }
            ConfigEffect::Ask => external_asks.push(path.clone()),
        }
    }
    let mut check_asks = Vec::new();
    for (action, resource) in &plan.checks {
        match rules.action_effect(action, resource) {
            ConfigEffect::Allow => {}
            ConfigEffect::Deny => {
                let source = rules.denial_source(action, resource);
                return PdpDecision::Deny(denied_permission(
                    tool,
                    ctx.agent_id,
                    action,
                    resource,
                    source,
                ));
            }
            ConfigEffect::Ask => check_asks.push((action.clone(), resource.clone())),
        }
    }
    if ctx.root_restricted {
        if crate::is_complex_root_restricted_tool(tool) {
            return PdpDecision::Deny(denied_by_complex_side_effect(
                tool,
                input,
                ctx.directory,
                ctx.flags.complex.level,
            ));
        }
        if ctx.root_tools_mode == escape_config::RootToolsMode::Orchestrator {
            if crate::is_orchestrator_blocked_tool(tool) {
                return PdpDecision::Deny(denied_by_complex_orchestrator_tool(
                    tool,
                    input,
                    ctx.directory,
                    ctx.flags.complex.level,
                ));
            }
            if super::actions::normalize_tool_name(tool) == "job" {
                let action = input
                    .get("action")
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                if !crate::is_orchestrator_allowed_job_action(action) {
                    return PdpDecision::Deny(denied_by_complex_orchestrator_tool(
                        tool,
                        input,
                        ctx.directory,
                        ctx.flags.complex.level,
                    ));
                }
            }
        }
    }
    if let Some(denial) = shell_guard_denial(tool, input) {
        return PdpDecision::Deny(denial);
    }
    if external_asks.is_empty() && check_asks.is_empty() {
        PdpDecision::Allow
    } else {
        PdpDecision::Ask {
            external: external_asks,
            checks: check_asks,
        }
    }
}

/// Rules-only allow check used by the sync eager-spawn path (the full PDP
/// still runs before execution in `run_tool`).
pub(crate) fn rules_allow_all(ctx: &PolicyContext, tool: &str, input: &Map<String, Value>) -> bool {
    if tool == "patch" {
        return false;
    }
    let rules = RuleView::new(ctx.config, ctx.agent_id, ctx.session_rules);
    let plan = build_permission_plan(ctx.config, tool, input, ctx.directory);
    for path in &plan.external {
        if rules.effect("external_directory", path) != ConfigEffect::Allow {
            return false;
        }
    }
    plan.checks
        .into_iter()
        .all(|(action, resource)| rules.action_effect(&action, &resource) == ConfigEffect::Allow)
}
