//! System-prompt extensions and policy signatures for external harness turns.

use escape_types::SessionInfo;

use super::super::session::SessionPolicyContext;
use super::super::types::ResolvedTurn;

pub(super) fn build_acp_system_append(
    turn: &ResolvedTurn,
    info: &SessionInfo,
    policy: &SessionPolicyContext,
    key_health: Option<String>,
) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    // `refresh_instructions` already populates `turn.system` with `agent_system`,
    // `mode_instructions(is_harness: true)`, capability profile, `team_role_instructions`,
    // and `<key-health>`. Only fall back when `turn.system` is empty (direct callers/tests).
    if turn.system.is_empty() {
        if let Some(base) = turn
            .agent_system
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            parts.push(base.to_owned());
        }
        for mode_block in
            crate::subagent::flags::mode_instructions(crate::subagent::flags::ModePromptContext {
                flags: policy.flags,
                explicit_mode: policy.explicit_mode.as_deref(),
                depth: policy.depth,
                role: policy.mode_role,
                is_heavy_agent: turn.agent_id == "heavy",
                can_spawn: policy.can_spawn,
                is_harness: true,
            })
        {
            if !mode_block.trim().is_empty() {
                parts.push(mode_block);
            }
        }
        if let Some(coord_block) =
            super::super::session::team_role_instructions(policy.node.as_ref(), info, policy.flags)
        {
            parts.push(coord_block);
        }
    } else {
        for sys in &turn.system {
            let trimmed = sys.trim();
            if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
                parts.push(trimmed.to_owned());
            }
        }
    }
    if let Some(acp_note) = acp_harness_orchestration_instructions(turn, policy) {
        parts.push(acp_note);
    }
    let graph_note = acp_structural_tools_instructions(turn, policy);
    if !graph_note.is_empty() {
        parts.push(graph_note);
    }
    if let Some(kh) = key_health {
        let trimmed = kh.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn acp_harness_orchestration_instructions(
    turn: &ResolvedTurn,
    policy: &SessionPolicyContext,
) -> Option<String> {
    if policy.root_restricted {
        let level = policy.flags.complex.level;
        if policy.root_tools_mode == escape_config::RootToolsMode::Orchestrator {
            return Some(format!(
                "[Antigravity ACP Runtime Tool Policy — Pure Orchestrator (Complex Level {level})]\n\
                 - Direct execution tools are disabled on this root session (`write`, `edit`, `patch`, `symbol_edit`, `read`, `glob`, `grep`, `code_intel`, `shell`, `lane`, mutating `job` actions, and native file/command tools fail with `complex_side_effect_denied` or `complex_orchestrator_tool_denied`).\n\
                 - Escape Agent orchestration tools stay exposed on your `escape-agent` MCP server as tools (NOT MCP resources — never call `list_resources`): `subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `skill*`, `compact_context`, and read-only `job` (`status`/`list`/`wait`). Call `key_health(include_models=true)` when helpful to inspect operator `models.notes`, token limits, live quotas, `allowedAgents`, and active `sessionSelections`.\n\
                 - Exact call contracts: open a fresh class coordinator with `subagent({{\"agent\":\"organizer\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; continue the SAME class `organizer` wave with `subagent({{\"sessionID\":\"ses_...\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; send short peer questions/notes with `talk({{\"to\":\"ses_...\",\"kind\":\"question\",\"text\":\"...\"}})`.\n\
                 - Keep `background: true` (or omit `background`) on `subagent`, and end your turn cleanly once class `organizer`s / workers are running so completion wakes you automatically."
            ));
        }
        return Some(format!(
            "[Antigravity ACP Runtime Tool Policy — Readonly Root (Complex Level {level})]\n\
             - Core direct capabilities remain available on this root session (governed by normal permission/sandbox rules): native `run_command`/`command_status`/`view_file`/`client_view_file`/`list_dir`/`find_by_name`/`grep_search`, MCP `read`/`glob`/`grep`/`code_intel`/`shell`/`job`/`lane`, and Escape Agent orchestration/goals/boxes/skills/plan/verify/coordinate tools (`subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `compact_context`).\n\
             - Only side-effecting direct mutation tools are restricted (`rootTools=readonly`): `write`, `edit`, `patch`, `symbol_edit`, and native write/edit tools (`replace_file_content`, `multi_replace_file_content`, `write_to_file`) fail with `reason_code=complex_side_effect_denied` and alternative `delegate` to `subagent(agent=\"organizer\", ...)`.\n\
             - Escape Agent tools are exposed directly on your `escape-agent` MCP server as tools (NOT MCP resources — never call `list_resources`).\n\
             - Exact call contracts: open a coordinator with `subagent({{\"agent\":\"organizer\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; continue the same class `organizer` wave with `subagent({{\"sessionID\":\"ses_...\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; send short peer questions/notes with `talk({{\"to\":\"ses_...\",\"kind\":\"question\",\"text\":\"...\"}})`.\n\
             - Keep `background: true` (or omit `background`) on `subagent`, and end your turn cleanly once `organizer` / workers are running so completion wakes you automatically."
        ));
    }
    if turn.agent_id == "foreman" {
        return Some(
            "[Antigravity ACP Foreman Tool Policy]\n\
             - You supervise the `job` conveyor belt (`queue`, `schedule`, `hold`, `release`, `merge`, `split`, `order`, `cancel`, `restart`, `status`, `wait`, `notify`) and serialized `shell` gates without editing application source files (`edit`/`write`/`patch` are denied).\n\
             - Use `job` conveyor controls to combine duplicate jobs, split failing pipelines, schedule timers/deps, and coordinate clean self-restarts; report compactly with `output_path`."
                .to_owned(),
        );
    }
    if policy.is_coordinator() || turn.agent_id == "organizer" {
        let verify_hint = if policy.flags.effective_foreman_enabled() {
            "delegate verification/conveyor/restart gates to `foreman` (multiple `foreman` instances allowed; no nested `foreman`)"
        } else {
            "`foreman` is disabled in session flags; delegate verification/build commands to `general` workers using `job`/`shell`"
        };
        return Some(format!(
            "[Antigravity ACP Coordinator Tool Policy]\n\
             - Direct shell execution and file edits are disabled on `organizer`; coordinate through `escape-agent` MCP tools (`key_health`, `subagent`, `roster`, `talk`, `session_write`, `digest`, `box_*`, `goal_*`) and reserve read-only inspection (`read`, `glob`, `grep`, `code_intel`) strictly for tiny verification spot-checks ({verify_hint}).\n\
             - When spawning workers that run on `antigravity-acp/*`, always keep `background: true` and finish your turn cleanly so queued ACP turns execute sequentially and your Turn-2 consolidated synthesis is delivered automatically once workers settle; do not block inside `roster(wait_all=true)` while waiting on serialized ACP workers."
        ));
    }
    if policy.can_spawn && (policy.flags.complex.enabled || policy.flags.heavy.enabled) {
        return Some(
            "[Antigravity ACP Runtime Integration]\n\
             - Escape Agent orchestration tools (`subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `job`, `compact_context`) are exposed on the `escape-agent` MCP server.\n\
             - Always spawn `subagent` calls with `background: true` (or omit `background`) when parent and child share the Antigravity ACP runtime so turns never deadlock waiting on the ACP session lock."
                .to_owned(),
        );
    }
    None
}

fn acp_structural_tools_instructions(turn: &ResolvedTurn, policy: &SessionPolicyContext) -> String {
    if policy.root_tools_mode == escape_config::RootToolsMode::Orchestrator {
        return "[Pure Orchestrator Delegation]\n\
             - Direct `code_intel`, `read`, `glob`, `grep`, `shell`, and `symbol_edit` are disabled on this root session; ask a class `organizer` (e.g. Class A: research) to run structural analysis and store concise findings in `tree` context boxes (`box_write`/`box_read`)."
            .to_owned();
    }
    if policy.root_restricted {
        return "[Structural Code Intelligence (`code_intel` via `escape-agent` MCP)]\n\
             - Core structural read/search/verify tools stay available on this readonly root: orient with `code_intel` (`recommend`, `git`, `pack_task`, `recall`, `overview`, `pattern`, `symbol`, `impact`, `pr_context`, `plan_lanes`, `verify`) and `read`/`glob`/`grep`; only direct mutation tools (`write`/`edit`/`patch`/`symbol_edit`) are restricted (`complex_side_effect_denied`) and must be delegated to `organizer`."
            .to_owned();
    }
    if policy.is_coordinator() || turn.agent_id == "organizer" {
        return "[Structural Verification Shortcuts (`code_intel`)]\n\
             - For quick coordinator spot-checks (file/ownership verification, partition/conflict scouting via `plan_lanes`, PR blast radius via `pr_context`, or gate verification), prefer `code_intel` (`recommend`, `git`, `pack_task`, `plan_lanes`, `owners`, `impact`, `pr_context`, `awareness`, `verify`, `quality`) over whole-file `read`."
            .to_owned();
    }
    "[Structural Code Intelligence (`code_intel` & `symbol_edit` via `escape-agent` MCP)]\n\
         - Orient with `code_intel(operation=\"pack_task\", query=...)` (`adaptive`/`with_graph`/`sections`, optional `partitions=2..16`), `recommend` (when unsure which op), `git` (`status`|`log`|`diff`|`show`), `recall`, `overview`, `communities`, `map` (`rank_by=centrality|authority|churn|churn_decay|coupling|risk`), `owners`, and `exemplar` before broad greps/reads.\n\
         - Target & inspect with `symbol`/`whereis` (gives handles) -> `expand(compress=true)`, `pattern` (AST `$X` or compound grep), `references`, `impact`, `safe_delete`, `exercises`, `layout`, `connect`/`path_between`, `lego`, `slice`, `cochange`, `trace`, and `batch` (up to 16 queries). Pass `precision=\"scip\"|\"lsp\"|\"hybrid\"` when needed.\n\
         - For whole-symbol edits, prefer `symbol_edit` (`preview` -> `replace`/`insert_before`/`insert_after`, or transactional `plan` with `dry_run=true|false`) and inspect `pr_context`, `awareness`, `quality(delta)`, and `verify(test_gate)`."
        .to_owned()
}

pub(super) fn acp_policy_signature(turn: &ResolvedTurn, policy: &SessionPolicyContext) -> String {
    let role_str = policy
        .node
        .as_ref()
        .map_or("primary", |row| row.role.as_str());
    let variant = turn.model_ref.variant.as_deref().unwrap_or_default();
    format!(
        "agent={}|role={}|model={}/{}#{}|complex={}:{}:{}|heavy={}:{}|rootTools={}|foreman={}|restrict={}",
        turn.agent_id,
        role_str,
        turn.model_ref.provider_id,
        turn.model_ref.id,
        variant,
        policy.flags.complex.enabled,
        policy.flags.complex.level,
        policy.flags.complex.effective_max_depth(),
        policy.flags.heavy.enabled,
        policy.flags.heavy.primary,
        policy.root_tools_mode.as_str(),
        policy.flags.effective_foreman_enabled(),
        policy.root_restricted
    )
}
