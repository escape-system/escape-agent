//! System-prompt extensions and policy signatures for external harness turns.

use escape_types::{
    MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME, MCP_BRIDGE_SERVER_NAME, SessionInfo, utc_date_ymd,
};

use crate::runtime::{HarnessPolicyNoteContext, HarnessTurnHook};

use super::super::session::SessionPolicyContext;
use super::super::types::ResolvedTurn;

pub(super) fn build_acp_system_append(
    turn: &ResolvedTurn,
    info: &SessionInfo,
    policy: &SessionPolicyContext,
    key_health: Option<String>,
    hook: &dyn HarnessTurnHook,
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
    let heading = runtime_heading(hook.runtime_label());
    if let Some(acp_note) = acp_harness_orchestration_instructions(turn, policy, &heading) {
        parts.push(acp_note);
    }
    let graph_note = acp_structural_tools_instructions(turn, policy);
    if !graph_note.is_empty() {
        parts.push(graph_note);
    }
    let note_ctx = HarnessPolicyNoteContext {
        agent_id: &turn.agent_id,
        model: &turn.model_ref,
        directory: &turn.directory,
        flags: policy.flags,
        root_restricted: policy.root_restricted,
        root_tools_mode: policy.root_tools_mode,
        is_coordinator: policy.is_coordinator() || turn.agent_id == "organizer",
        can_spawn: policy.can_spawn,
        foreman_enabled: policy.flags.effective_foreman_enabled(),
    };
    if let Some(hook_note) = hook.policy_prompt_notes(&note_ctx) {
        let trimmed = hook_note.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    if let Some(kh) = key_health {
        let trimmed = kh.trim();
        if !trimmed.is_empty() && !parts.iter().any(|existing| existing == trimmed) {
            parts.push(trimmed.to_owned());
        }
    }
    parts.push(acp_runtime_context_block(turn));
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

fn runtime_heading(label: &str) -> String {
    let trimmed = label.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("external harness") {
        return "External Harness".to_owned();
    }
    trimmed.to_owned()
}

fn acp_runtime_context_block(turn: &ResolvedTurn) -> String {
    let directory = turn.directory.trim();
    let directory = if directory.is_empty() {
        "(unknown)"
    } else {
        directory
    };
    let tools = if turn.tool_names.is_empty() {
        "none".to_owned()
    } else {
        turn.tool_names.join(", ")
    };
    format!(
        "[Escape Agent Runtime Context]\n\
         - working directory: {directory}\n\
         - platform: {} {}\n\
         - date (UTC): {}\n\
         - available escape-agent tools: {tools}\n\
         - tool usage: Escape Agent tools are exposed through the `{MCP_BRIDGE_SERVER_NAME}` MCP bridge (`{MCP_BRIDGE_SERVER_NAME}` or orchestration-only `{MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME}`). When the harness profile disables vendor built-in tools, use only the bridged Escape Agent tools above. Call them directly, pass the `expectation` contract on every call, and follow the policy blocks above.",
        std::env::consts::OS,
        std::env::consts::ARCH,
        utc_date_ymd(escape_types::now_millis()),
    )
}

fn acp_harness_orchestration_instructions(
    turn: &ResolvedTurn,
    policy: &SessionPolicyContext,
    heading: &str,
) -> Option<String> {
    if policy.root_restricted {
        let level = policy.flags.complex.level;
        if policy.root_tools_mode == escape_config::RootToolsMode::Orchestrator {
            return Some(format!(
                "[{heading} Runtime Tool Policy — Pure Orchestrator (Complex Level {level})]\n\
                 - Direct execution tools are disabled on this root session (`write`, `edit`, `patch`, `symbol_edit`, `read`, `glob`, `grep`, `code_intel`, `shell`, `lane`, and mutating `job` actions fail with `complex_side_effect_denied` or `complex_orchestrator_tool_denied`).\n\
                 - Escape Agent orchestration tools stay exposed on your `{MCP_BRIDGE_SERVER_NAME}` MCP server as tools (NOT MCP resources — never call `list_resources`): `subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `skill*`, `compact_context`, and read-only `job` (`status`/`list`/`wait`). Call `key_health(include_models=true)` when helpful to inspect operator `models.notes`, token limits, live quotas, `allowedAgents`, and active `sessionSelections`.\n\
                 - Exact call contracts: open a fresh class coordinator with `subagent({{\"agent\":\"organizer\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; continue the SAME class `organizer` wave with `subagent({{\"sessionID\":\"ses_...\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; send short peer questions/notes with `talk({{\"to\":\"ses_...\",\"kind\":\"question\",\"text\":\"...\"}})`.\n\
                 - Keep `background: true` (or omit `background`) on `subagent`, and end your turn cleanly once class `organizer`s / workers are running so completion wakes you automatically."
            ));
        }
        return Some(format!(
            "[{heading} Runtime Tool Policy — Readonly Root (Complex Level {level})]\n\
             - Core read, search, verify, and execution tools exposed via your `{MCP_BRIDGE_SERVER_NAME}` MCP bridge remain available on this root session (governed by normal permission/sandbox rules): `read`, `glob`, `grep`, `code_intel`, `shell`, `job`, `lane`, plus Escape Agent orchestration/goals/boxes/skills/plan/verify/coordinate tools (`subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `compact_context`).\n\
             - Direct mutation tools are restricted (`rootTools=readonly`): `write`, `edit`, `patch`, and `symbol_edit` fail with `reason_code=complex_side_effect_denied` and alternative `delegate` to `subagent(agent=\"organizer\", ...)`. Vendor built-in tools are disabled whenever the harness profile routes all tool calls through the MCP bridge.\n\
             - Escape Agent tools are exposed directly on your `{MCP_BRIDGE_SERVER_NAME}` MCP server as tools (NOT MCP resources — never call `list_resources`).\n\
             - Exact call contracts: open a coordinator with `subagent({{\"agent\":\"organizer\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; continue the same class `organizer` wave with `subagent({{\"sessionID\":\"ses_...\",\"description\":\"...\",\"prompt\":\"...\",\"background\":true}})`; send short peer questions/notes with `talk({{\"to\":\"ses_...\",\"kind\":\"question\",\"text\":\"...\"}})`.\n\
             - Keep `background: true` (or omit `background`) on `subagent`, and end your turn cleanly once `organizer` / workers are running so completion wakes you automatically."
        ));
    }
    if turn.agent_id == "foreman" {
        return Some(format!(
            "[{heading} Foreman Tool Policy]\n\
             - You supervise the `job` conveyor belt (`queue`, `schedule`, `hold`, `release`, `merge`, `split`, `order`, `cancel`, `restart`, `status`, `wait`, `notify`) and serialized `shell` gates without editing application source files (`edit`/`write`/`patch` are denied).\n\
             - Use `job` conveyor controls to combine duplicate jobs, split failing pipelines, schedule timers/deps, and coordinate clean self-restarts; report compactly with `output_path`."
        ));
    }
    if policy.is_coordinator() || turn.agent_id == "organizer" {
        let verify_hint = if policy.flags.effective_foreman_enabled() {
            "delegate verification/conveyor/restart gates to `foreman` (multiple `foreman` instances allowed; no nested `foreman`)"
        } else {
            "`foreman` is disabled in session flags; delegate verification/build commands to `general` workers using `job`/`shell`"
        };
        let provider = &turn.model_ref.provider_id;
        return Some(format!(
            "[{heading} Coordinator Tool Policy]\n\
             - Direct shell execution and file edits are disabled on `organizer`; coordinate through `{MCP_BRIDGE_SERVER_NAME}` MCP tools (`key_health`, `subagent`, `roster`, `talk`, `session_write`, `digest`, `box_*`, `goal_*`) and reserve read-only inspection (`read`, `glob`, `grep`, `code_intel`) strictly for tiny verification spot-checks ({verify_hint}).\n\
             - When spawning workers that run on a serialized external harness (including `{provider}/*`), always keep `background: true` and finish your turn cleanly so queued harness turns execute sequentially and your Turn-2 consolidated synthesis is delivered automatically once workers settle; do not block inside `roster(wait_all=true)` while waiting on serialized harness workers."
        ));
    }
    if policy.can_spawn && (policy.flags.complex.enabled || policy.flags.heavy.enabled) {
        return Some(format!(
            "[{heading} Runtime Integration]\n\
             - Escape Agent orchestration tools (`subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `goal_*`, `box_*`, `job`, `compact_context`) are exposed on the `{MCP_BRIDGE_SERVER_NAME}` MCP server.\n\
             - Always spawn `subagent` calls with `background: true` (or omit `background`) when parent and child share this external harness runtime so turns never deadlock waiting on the harness session lock."
        ));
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
        return format!(
            "[Structural Code Intelligence (`code_intel` via `{MCP_BRIDGE_SERVER_NAME}` MCP)]\n\
             - Core structural read/search/verify tools stay available on this readonly root: orient with `code_intel` (`recommend`, `git`, `pack_task`, `recall`, `overview`, `pattern`, `symbol`, `impact`, `pr_context`, `plan_lanes`, `verify`) and `read`/`glob`/`grep`; only direct mutation tools (`write`/`edit`/`patch`/`symbol_edit`) are restricted (`complex_side_effect_denied`) and must be delegated to `organizer`."
        );
    }
    if policy.is_coordinator() || turn.agent_id == "organizer" {
        return "[Structural Verification Shortcuts (`code_intel`)]\n\
             - For quick coordinator spot-checks (file/ownership verification, partition/conflict scouting via `plan_lanes`, PR blast radius via `pr_context`, or gate verification), prefer `code_intel` (`recommend`, `git`, `pack_task`, `plan_lanes`, `owners`, `impact`, `pr_context`, `awareness`, `verify`, `quality`) over whole-file `read`."
            .to_owned();
    }
    format!(
        "[Structural Code Intelligence (`code_intel` & `symbol_edit` via `{MCP_BRIDGE_SERVER_NAME}` MCP)]\n\
         - Orient with `code_intel(operation=\"pack_task\", query=...)` (`adaptive`/`with_graph`/`sections`, optional `partitions=2..16`), `recommend` (when unsure which op), `git` (`status`|`log`|`diff`|`show`), `recall`, `overview`, `communities`, `map` (`rank_by=centrality|authority|churn|churn_decay|coupling|risk`), `owners`, and `exemplar` before broad greps/reads.\n\
         - Target & inspect with `symbol`/`whereis` (gives handles) -> `expand(compress=true)`, `pattern` (AST `$X` or compound grep), `references`, `impact`, `safe_delete`, `exercises`, `layout`, `connect`/`path_between`, `lego`, `slice`, `cochange`, `trace`, and `batch` (up to 16 queries). Pass `precision=\"scip\"|\"lsp\"|\"hybrid\"` when needed.\n\
         - For whole-symbol edits, prefer `symbol_edit` (`preview` -> `replace`/`insert_before`/`insert_after`, or transactional `plan` with `dry_run=true|false`) and inspect `pr_context`, `awareness`, `quality(delta)`, and `verify(test_gate)`."
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::subagent::flags::ModeSessionRole;
    use escape_config::{RootToolsMode, SessionFlags};
    use escape_llm::{Catalog, LlmClient, SharedLlmClient};
    use escape_types::{ModelRef, ProjectId, SessionId, SessionLocation, SessionTimes, Tokens};

    struct TestHook {
        label: &'static str,
        note: Option<&'static str>,
    }

    #[async_trait::async_trait]
    impl HarnessTurnHook for TestHook {
        fn handles(&self, _model: &ModelRef) -> bool {
            true
        }

        fn runtime_label(&self) -> &str {
            self.label
        }

        fn policy_prompt_notes(&self, _context: &HarnessPolicyNoteContext<'_>) -> Option<String> {
            self.note.map(str::to_owned)
        }

        async fn run_turn(
            &self,
            _request: crate::runtime::HarnessTurnRequest,
            _cancel: crate::runtime::HarnessCancelToken,
            _events: tokio::sync::mpsc::UnboundedSender<crate::runtime::HarnessStreamEvent>,
        ) -> crate::runtime::HarnessTurnOutcome {
            unreachable!("not executed in policy unit test")
        }
    }

    fn sample_turn(agent_id: &str, provider: &str, model_id: &str) -> ResolvedTurn {
        let catalog_json = serde_json::json!({
            "test": {
                "id": "test",
                "name": "Test",
                "env": ["TEST_KEY"],
                "models": {
                    "alpha": {
                        "id": "alpha",
                        "type": "chat",
                        "name": "Alpha",
                        "release_date": "2025-01-02",
                        "modalities": {"input": ["text"], "output": ["text"]},
                        "capabilities": {"tools": {"supported": true}, "temperature": true},
                        "limit": {"context": 100_000, "output": 10_000},
                        "cost": {"text": {"input": {"price": 1}, "output": {"price": 2}}},
                        "api": {"chat-completions": {"base_url": "http://unused.invalid", "sdk": {"aisdk": "@ai-sdk/openai-compatible"}}}
                    }
                }
            }
        });
        let catalog = Catalog::from_snapshot(&catalog_json.to_string()).expect("catalog");
        let client = SharedLlmClient::new(LlmClient::new().expect("client"));
        let mut resolved = client.resolve_model(&catalog, "test/alpha").expect("model");
        resolved.model.provider_id = escape_llm::SharedStr::intern(provider);
        resolved.model.id = escape_llm::SharedStr::intern(model_id);
        provider.clone_into(&mut resolved.provider.id);
        let info = sample_info();
        ResolvedTurn {
            info,
            directory: "/tmp/work".to_owned(),
            agent_id: agent_id.to_owned(),
            agent_system: None,
            model_ref: ModelRef::new(provider, model_id),
            model: resolved,
            agent_request: crate::turn::types::AgentRequestOverrides::default(),
            tool_output: crate::turn::types::ToolOutputLimits::default(),
            context_window: 100_000,
            base_max_steps: 20,
            max_steps: 20,
            session_rules: Vec::new(),
            registry: std::sync::Arc::new(escape_tools::ToolRegistry::new()),
            tools: Vec::new(),
            tool_names: vec!["read".to_owned(), "subagent".to_owned()],
            system: Vec::new(),
            epoch_supplement: None,
            flags: SessionFlags::default(),
            heavy_mode: false,
            tools_built: true,
        }
    }

    fn sample_info() -> SessionInfo {
        SessionInfo {
            id: SessionId::from_wire("ses_test"),
            parent_id: None,
            fork: None,
            project_id: ProjectId::from_wire("proj_test"),
            agent: None,
            model: None,
            cost: 0.0,
            tokens: Tokens::default(),
            outcome: None,
            time: SessionTimes {
                created: 0,
                updated: 0,
                busy: None,
                idle: None,
                viewed: None,
                archived: None,
            },
            title: Some("Test".to_owned()),
            location: SessionLocation::new("/tmp/work"),
            subpath: None,
            metadata: None,
            permissions: None,
            revert: None,
        }
    }

    #[test]
    fn readonly_root_prompt_is_provider_neutral_and_consistent_about_builtin_tools() {
        let mut flags = SessionFlags::default();
        flags.complex.enabled = true;
        flags.complex.level = 2;
        let policy = SessionPolicyContext {
            node: None,
            flags,
            explicit_mode: None,
            depth: 0,
            is_primary_session: true,
            mode_role: ModeSessionRole::PrimaryRoot,
            can_spawn: true,
            root_restricted: true,
            root_tools_mode: RootToolsMode::Readonly,
        };
        let turn = sample_turn("engineer", "claude-acp", "sonnet-4");
        let info = sample_info();
        let hook = TestHook {
            label: "Claude ACP",
            note: Some("[Claude ACP Note]\nUse bridge tools cleanly."),
        };

        let prompt =
            build_acp_system_append(&turn, &info, &policy, None, &hook).expect("system append");

        assert!(prompt.contains("[Claude ACP Runtime Tool Policy — Readonly Root"));
        assert!(prompt.contains(MCP_BRIDGE_SERVER_NAME));
        assert!(prompt.contains(MCP_BRIDGE_ORCHESTRATOR_SERVER_NAME));
        assert!(prompt.contains("[Claude ACP Note]"));
        assert!(!prompt.contains("Antigravity ACP"));
        assert!(!prompt.contains("antigravity-acp"));
        assert!(!prompt.contains("`agy`"));
        for fake_native in [
            "run_command",
            "command_status",
            "view_file",
            "client_view_file",
            "list_dir",
            "find_by_name",
            "grep_search",
            "replace_file_content",
            "multi_replace_file_content",
            "write_to_file",
        ] {
            assert!(
                !prompt.contains(fake_native),
                "prompt must not claim vendor-specific native tool `{fake_native}` is available:\n{prompt}"
            );
        }
    }

    #[test]
    fn coordinator_prompt_uses_turn_provider_and_default_external_harness_heading() {
        let mut flags = SessionFlags::default();
        flags.complex.enabled = true;
        flags.complex.level = 4;
        let policy = SessionPolicyContext {
            node: None,
            flags,
            explicit_mode: None,
            depth: 0,
            is_primary_session: false,
            mode_role: ModeSessionRole::Coordinator,
            can_spawn: true,
            root_restricted: false,
            root_tools_mode: RootToolsMode::Full,
        };
        let turn = sample_turn("organizer", "codex-acp", "gpt-5");
        let info = sample_info();
        let hook = TestHook {
            label: "external harness",
            note: None,
        };

        let prompt =
            build_acp_system_append(&turn, &info, &policy, None, &hook).expect("system append");

        assert!(prompt.contains("[External Harness Coordinator Tool Policy]"));
        assert!(prompt.contains("`codex-acp/*`"));
        assert!(!prompt.contains("Antigravity"));
        assert!(!prompt.contains("antigravity-acp"));
    }
}
