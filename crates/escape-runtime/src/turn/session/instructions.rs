use escape_config::{ConfigService, Effect as ConfigEffect, PermissionRule, SessionFlags};
use escape_types::{Effect as WireEffect, SessionInfo};
use serde_json::Value;

/// Returns `true` when `name` is a side-effecting direct mutation tool
/// restricted on Complex Level 2-4 primary roots.
///
/// Core read/plan/verify/coordinate capabilities (`read`, `glob`, `grep`,
/// `code_intel`, `code_map`, `shell`, `job`, `lane`, orchestration/goals/
/// boxes/skills) are never stripped by Complex level, role, flag, or depth.
#[must_use]
pub fn is_complex_root_restricted_tool(name: &str) -> bool {
    matches!(name, "write" | "edit" | "patch" | "symbol_edit")
}

pub(crate) fn is_root_restricted_tool_for(name: &str, flags: SessionFlags) -> bool {
    flags.complex.restricts_root_tools() && is_complex_root_restricted_tool(name)
}

pub(crate) fn agent_is_primary(config: &ConfigService, agent_id: &str) -> bool {
    config.agent(agent_id).and_then(|agent| {
        agent
            .get("mode")
            .and_then(Value::as_str)
            .map(|mode| mode == "subagent")
    }) != Some(true)
}

pub(crate) fn team_role_instructions(
    node: Option<&escape_store::SessionNodeRow>,
    info: &SessionInfo,
    flags: SessionFlags,
) -> Option<String> {
    if let Some(coord) = info
        .metadata
        .as_ref()
        .and_then(|meta| meta.get("coordinatorID"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return Some(format!(
            "[Team Coordinator: {coord}]\n\
             - You were dispatched by team coordinator `{coord}` onto the main session's tree.\n\
             - Route all progress updates, blocker questions, and escalations via `talk(to=\"{coord}\", ...)` and do NOT message the root session directly unless `{coord}` is unavailable."
        ));
    }
    let node = node?;
    if node.role == "coordinator"
        && let Some(logical_parent) = node.peer_id.as_deref().or(node.parent_id.as_deref())
    {
        let placement = if node.peer_id.is_some() {
            format!(
                "You are placed at the same level as main session `{logical_parent}` (`peerID: \"{logical_parent}\"`)"
            )
        } else {
            format!("Your parent session is `{logical_parent}`")
        };
        let worker_list = if flags.heavy.enabled {
            "`general`, `explore`, `heavy`, `ui`, `docs`, `foreman`"
        } else {
            "`general`, `explore`, `ui`, `docs`, `foreman` (`heavy` disabled in flags)"
        };
        let heavy_pref = if flags.heavy.primary && flags.heavy.enabled {
            "\n- Heavy preference is active: favor dispatching `heavy` workers for deep whole-file analysis or complex multi-module edits while routing searches to `explore` and compile/lint/test/conveyor supervision to `foreman`."
        } else {
            ""
        };
        return Some(format!(
            "[Coordinator Placement]\n\
             - {placement}. Worker subagents you spawn ({worker_list}) automatically attach onto `{logical_parent}` (`coordinatorID: \"{}\"`) while completion notifications, `roster` barriers, `digest`, and `talk` updates route back to you until you deliver ONE consolidated synthesis to `{logical_parent}` (end cleanly when driven by `subagent`, or call `talk(to=\"{logical_parent}\", kind=\"answer\", ...)` when replying to a direct `<peer>` wakeup).\n\
             - Runtime mechanical rules: spawn policy, budgets, default model/healthy-key resolution (same-model rotation, no fallback), completion watchers, retries, and roster waits apply automatically; honor your role boundary (organizer does not spawn another organizer; one foreman per tree), use tree context boxes (`box_write`/`box_read`) for cross-phase handoff, grant sibling talk explicitly with `allow_peers`, and message `foreman` only with a conveyor `topic` (`build|test|conveyor|deploy|verification|job`).{heavy_pref}",
            node.id
        ));
    }
    None
}

pub(super) fn session_rules(info: &SessionInfo) -> Vec<PermissionRule> {
    info.permissions
        .clone()
        .unwrap_or_default()
        .into_iter()
        .map(|rule| {
            let effect = match rule.effect {
                WireEffect::Allow => ConfigEffect::Allow,
                WireEffect::Deny => ConfigEffect::Deny,
                WireEffect::Ask => ConfigEffect::Ask,
            };
            PermissionRule::new(rule.action, rule.resource, effect)
        })
        .collect()
}
