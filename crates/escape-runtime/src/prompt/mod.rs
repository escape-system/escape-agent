//! System prompt assembly and transcript conversion.
//!
//! The system prefix is exactly two parts: the agent's `system` string (or the
//! documented default when absent) followed by the rendered instruction
//! builtins. Empty skill and discovery sources are omitted rather than
//! rendered as blank blocks, so the prompt-cache prefix only changes when a
//! real source changes.

use std::fmt::Write as _;

use crate::instructions;

mod model;
mod sources;
mod transcript;

#[cfg(test)]
mod tests;

pub use model::model_ref;
#[cfg(test)]
pub(crate) use sources::skill_source;
pub use sources::{
    InstructionAssembly, InstructionContext, assemble_instructions, builtin_sources,
    instruction_sources,
};
pub use transcript::{last_user_text, messages_from_store};

/// Instruction appended when the step budget is exhausted. The final request
/// is made with tools disabled and asks the model to answer from what it has.
pub const MAX_STEPS_PROMPT: &str = "\
You have reached the step limit for this request. Do not call any more tools. \
Answer the user using the information gathered so far, and state clearly \
anything that remains unverified. The deterministic budget policy was consulted \
and denied an extension this turn; do not promise another retry.";

/// Early-warning notice appended while tool-enabled steps remain. Unlike
/// [`MAX_STEPS_PROMPT`] this does NOT disable tools: the agent may finish
/// verification, or request a bounded extension through `goal_update` and the
/// observer (`repair.request_budget_extension`). Must be sent at every
/// `stepsRemaining <= 5` boundary, not only at exactly 5 or 1.
pub const STEP_BUDGET_WARNING: &str = "\
Step budget notice: tool-enabled steps are running low. Finish pending \
verification or commits now, or request a bounded extension via `goal_update` \
and the observer (`repair.request_budget_extension`). Tools remain enabled.";

/// Instruction appended when a step finishes with `FinishReason::Length` and no
/// tool calls so the model can finish a truncated response cleanly.
pub const CONTINUE_AFTER_OUTPUT_LIMIT_PROMPT: &str = "\
Your previous response was cut off because it hit the output token limit. \
Continue directly from where you stopped without repeating prior text.";

/// Instruction appended when a step stops normally (`FinishReason::Stop`) with
/// zero visible answer text and zero tool calls (for example, reasoning-only or
/// completely empty output).
pub const EMPTY_RESPONSE_CONTINUATION_PROMPT: &str = "\
Your previous response ended without any visible answer or tool call. \
Provide your final answer or the next tool call now without repeating hidden reasoning.";

/// Default system prompt used when the selected agent has no `system` field.
///
/// It advertises the tool names actually offered for this request and embeds
/// the working directory and platform. Rules are deliberately short: tools
/// carry their own descriptions, and long prompts cost cache space.
#[must_use]
pub fn default_system_prompt(tool_names: &[String], directory: &str) -> String {
    default_system_prompt_with_boxes(tool_names, directory, false)
}

/// [`default_system_prompt`] with a note when `<boxes scope="project">` is part
/// of this request's instruction prefix.
#[must_use]
pub fn default_system_prompt_with_boxes(
    tool_names: &[String],
    directory: &str,
    has_project_boxes: bool,
) -> String {
    let tools = if tool_names.is_empty() {
        "none".to_owned()
    } else {
        tool_names.join(", ")
    };
    let mut prompt = format!(
        "You are Escape Agent, an AI coding agent working in the user's terminal.\n\
         \n\
         Help with software engineering tasks: read code, make focused edits, run \
         commands, and explain what you did. Be concise and act on information that is \
         already in the repository instead of asking for it. Never invent file contents, \
         command output, or test results.\n\
         \n\
         Available tools: {tools}.\n\
         \n\
         Rules:\n\
         - Call tools with JSON that matches the provided schema. Every call carries an \
         `expectation` object; it is a contract, not a tool argument.\n\
         - Read a file before editing it. Prefer small edits over rewrites.\n\
         - Use the shell only for commands that genuinely need a shell.\n\
         - When a tool fails, report the failure and try a different approach.\n\
         - Finish with a direct answer; do not describe hidden reasoning.\n"
    );
    append_capability_routing(&mut prompt, tool_names, has_project_boxes);
    let _ = write!(
        prompt,
        "\n\
         Environment:\n\
         - working directory: {directory}\n\
         - platform: {} {}\n",
        std::env::consts::OS,
        std::env::consts::ARCH,
    );
    prompt
}

fn has_tool(tool_names: &[String], name: &str) -> bool {
    tool_names.iter().any(|tool| tool == name)
}

fn has_any_tool(tool_names: &[String], names: &[&str]) -> bool {
    names.iter().any(|name| has_tool(tool_names, name))
}

fn append_capability_routing(prompt: &mut String, tool_names: &[String], has_project_boxes: bool) {
    append_coordination_and_box_routing(prompt, tool_names, has_project_boxes);
    append_workspace_and_workflow_routing(prompt, tool_names);
}

fn append_coordination_and_box_routing(
    prompt: &mut String,
    tool_names: &[String],
    has_project_boxes: bool,
) {
    if has_tool(tool_names, "subagent") {
        prompt.push_str(
            "- When the user explicitly asks you to spawn subagents, call `subagent` before reading \
             files or running commands; give each child a self-contained prompt. Otherwise delegate \
             self-contained parallel work with `subagent` instead of doing everything yourself; omit \
             `agent` to use the configured default, use `explore` for read-only searches, and use \
             `foreman` (when enabled) for conveyor-supervised compile/lint/test/schedule/restart workflows. Pass \
             `partitions` (2..16) to auto-split cross-module tasks using `code_intel` graph partitioning \
             so parallel workers stay disjoint with minimal `<shared_core>` overhead. At Complex Level 4, \
             for multi-worker tasks that need `key_health` inspection, model/key routing across providers, \
             retries, and single-report consolidation, delegate to per-class coordinator `agent: \"organizer\"` \
             (`role: \"coordinator\"`, placed as a `peerID` peer at your level — open a fresh \
             `organizer` per distinct class/phase such as research vs implementation vs verification \
             and hand off state via shared `tree` context boxes; reuse a class's `sessionID` only for \
             follow-up waves inside that same class). Multiple `foreman` instances are allowed when \
             enabled (per class or lane; no nested `foreman`). Several independent spawns may be issued \
             in one step; `background: true` returns immediately and wakes you automatically when finished \
             (do not poll `roster` repeatedly between steps).\n\
             - Subagent continuation & report recovery: when any worker subagent fails, hits a \
             provider/stream error or cooldown, or times out, ALWAYS resume that same session via \
             `subagent(sessionID=\"<existing_id>\", prompt=\"...\", background=true)` so its prior \
             reads and context are preserved — NEVER spawn a fresh duplicate `(retry)` subagent. \
             To inspect or re-forward a completed child's report, call `digest(session_id=\"<existing_id>\")` \
             or ask that same child via `subagent(sessionID=...)` / `talk(to=..., kind=\"question\", request_reply=true)` \
             — NEVER spawn a new helper agent just to re-forward another child's output.\n",
        );
    }
    if has_any_tool(tool_names, &["talk", "roster", "session_write", "digest"]) {
        let mut parts = Vec::new();
        if has_tool(tool_names, "roster") {
            parts.push(
                "`roster` (`wait_seconds` + `wait_all: true` blocks quietly until an entire wave settles; never poll with sleep)",
            );
        }
        if has_tool(tool_names, "talk") {
            parts.push("`talk` (send/request asynchronous peer or parent/coordinator messages)");
        }
        if has_tool(tool_names, "session_write") {
            parts.push("`session_write` (`delivery=\"queue\"` queues or wakes an idle child; `delivery=\"steer\"` interrupts/injects urgently mid-turn)");
        }
        if has_tool(tool_names, "digest") {
            parts.push("`digest` (summarize a child session transcript compactly)");
        }
        let _ = writeln!(prompt, "- Subagent coordination: {}.", parts.join("; "));
    }
    if has_any_tool(
        tool_names,
        &["goal_set", "goal_update", "goal_complete", "goal_status"],
    ) {
        prompt.push_str(
            "- When working under an active goal, call `goal_complete` with evidence references \
             (tool or message IDs) when finishing a criterion, or `goal_update` to record progress \
             for the observer; if a task genuinely needs more steps, request a bounded extension via \
             `goal_update` and the observer (`request_budget_extension`).\n",
        );
    }
    if has_any_tool(
        tool_names,
        &[
            "box_list",
            "box_read",
            "box_write",
            "box_edit",
            "box_search",
            "box_meta",
            "box_delete",
        ],
    ) {
        prompt.push_str(
            "- Context boxes (`box_*`) cover both in-session working state (`scope=\"tree\"` \
             shared across your parent/subagent tree, `scope=\"session\"` private scratchpad; \
             `stable` survives compactions while `temporary` expires) and cross-session project \
             knowledge (`scope=\"project\"`, durable per project with key + required `description`). \
             Only their index/descriptions appear automatically; inspect relevant boxes on demand \
             via `box_read` or `box_search`, and use `box_write`/`box_edit`/`box_meta` for focused updates.\n",
        );
    }
    if has_project_boxes {
        prompt.push_str(
            "- Project boxes (`<boxes scope=\"project\">` above) list durable cross-session notes \
             by key, size, and description — read only the ones relevant to the task via `box_read`.\n",
        );
    }
}

fn append_workspace_and_workflow_routing(prompt: &mut String, tool_names: &[String]) {
    if has_tool(tool_names, "code_intel") || has_tool(tool_names, "code_map") {
        prompt.push_str(
            "- Prefer `code_intel` FIRST before repeated `grep`, `shell` pipes, or whole-file `read` calls:\n  \
               - **Unsure / Git**: use `recommend(query=\"what you need\")` to pick the optimal operation, and `git(query=\"status\"|\"log[:N]\"|\"diff[:ref]\"|\"show:<rev>\")` for read-only git inspection without shell pipe denials.\n  \
               - **Orient & Plan**: use `pack_task` (`adaptive=true`/`with_graph=true`/`sections=true`, or `partitions=2..16` for parallel multi-agent slices), `recall` for Markdown/docs/memory search, `overview` (`report` | `tree` | `external_surface` | `mermaid` | `lint` | `doctor` | `notes`), `communities`, `map` (`rank_by`: `centrality` | `authority` | `churn` | `churn_decay` | `coupling` | `risk`), `owners`, `plan_lanes` (predict worker conflicts / `merge:<ref1>..<ref2>`), and `exemplar` BEFORE writing new abstractions so new code matches repo style.\n  \
               - **Locate & Pattern-Search**: use `symbol` / `whereis` to find definitions + edges + edit handles (`sym#...` / `@FILE:LINE`), `pattern` for structural `$X` patterns / `grep:` + `and` + `not` + `grep_in=code|any` / `match:` S-exprs / `regex:`, `expand(compress=true)` to read exact bodies without loading whole files, `references`, `impact`, `safe_delete` before removing symbols, `exercises` to map tests -> target symbols, `connect` / `path_between`, `trace`, and `batch` (up to 16 mixed lookups).\n  \
               - **Deep & Pre-Stop Checks**: use `lego` (trait/interface impls), `slice` (`var` + `flow: back|fwd|both`), `layout` (`<SYM>` | `affinity[:SYM]`), `cochange`, `mentions` + `doc_drift`, `flags`, `stray`, `pr_context`, `affected` / `awareness`, `quality` (`delta` | `baseline` | `dead_code` | `clones` | `hotspots` | `deps` | `seams`), and `verify` (`claim` | `test_gate[:csv]` | `edit_check:SYM`). Pass `precision: \"scip\" | \"lsp\" | \"hybrid\"` when compiler-exact typing is needed.\n",
        );
    }
    if has_tool(tool_names, "symbol_edit") {
        prompt.push_str(
            "- Prefer `symbol_edit` (`replace`, `insert_before`, `insert_after`, `preview`, or transactional multi-symbol `plan` with `dry_run=true|false`) over brittle text matching when updating or annotating whole functions, structs, methods, or classes by `SYM`, `file:SYM`, or `@FILE:LINE` (use `preview`/`plan` with `dry_run` before risky contract changes, inspect `contract_warnings` & `tests_to_run`, and act on `<lsp_diagnostics>` / `<post_edit_radar>`).\n",
        );
    }
    if has_tool(tool_names, "job") {
        prompt.push_str(
            "- Job conveyor & timer scheduler (`job`): inspect `status`/`list` for active/queued/held/scheduled jobs before submitting duplicate runs; when mutating `job` actions are allowed by the current mode/role, `queue` submits a command with automatic `tree_rev` cargo coalescing and completion wakeup (`notify: true`), `schedule` sets delayed/interval/cron/dependency timers, `hold`/`release`/`order`/`merge`/`split` supervise the belt (assign to `foreman` when enabled), and `restart` requests a clean self-restart with post-boot LLM resume.\n",
        );
    } else if has_tool(tool_names, "shell") {
        prompt.push_str(
            "- Build and test commands (`cargo`, `npm`/`pnpm`/`bun`/`yarn`, `pytest`, `go test`, etc.) \
             serialize cleanly on the `job` conveyor belt (`background: true` returns immediately and notifies you on finish).\n",
        );
    }
    if has_tool(tool_names, "skill") {
        prompt.push_str(
            "- Load matching project/workflow skills with `skill` before repeating multi-step procedures.\n",
        );
    }
    if has_tool(tool_names, "skill_write") {
        prompt.push_str(
            "- When you discover or complete a repeatable multi-step engineering workflow or \
             project-specific convention that future sessions will repeat, persist it as a reusable \
             skill using `skill_write`. Keep bodies under 200 lines and include a '## When to use' section.\n",
        );
    }
    if has_tool(tool_names, "compact_context") {
        prompt.push_str(
            "- You may compact your own session by calling `compact_context` with a short `note` \
             saying why. It does not run inline: the request is queued and the compaction happens \
             at the next turn boundary, after this turn. Call it when the conversation is roughly \
             60-70% of the model's context window, or before starting a long multi-step task.\n",
        );
    }
    append_harness_mechanics(prompt, tool_names);
}

fn append_harness_mechanics(prompt: &mut String, tool_names: &[String]) {
    let mut notes: Vec<&'static str> = Vec::new();
    if has_tool(tool_names, "shell") {
        notes.push(
            "- `shell` process & cgroup rules: shell commands inherit the server cgroup and turn cancellation token. \
             NEVER run `systemctl stop`, `systemctl restart`, or `systemctl reload` on the host service directly in `shell` (it terminates the server and kills your own shell mid-command under `KillMode=control-group`); for service restarts use `systemd-run --on-active=1 ...` or hand off to the user. Avoid spawning unmanaged background daemons or `sleep` polling loops.",
        );
    }
    if has_tool(tool_names, "subagent") {
        notes.push(
            "- `subagent` consequences: runs in the background by default unless `background: false`. Pass `sessionID` to continue an existing direct child — including ANY failed, timed-out, or interrupted worker whose context/file reads should be preserved — or the same class's peer coordinator (`organizer`) for follow-up waves inside that class, with guaranteed completion delivery (NEVER spawn a duplicate `(retry)` session or a forwarding agent when an existing `sessionID` holds the work; prefer `subagent(sessionID=...)` over `talk` when launching another work turn; for a distinct class/phase such as research vs implementation vs verification, open a fresh `organizer` and hand off via `tree` context boxes). Only pass `model` when intentionally choosing a verified model listed in `key_health(include_models=true)` (when `favorites`, `chain`/`chains`, or `agentModels` are configured, stay strictly within those curated models; omit `model` to follow configured defaults/parent model). Omitting `key` (or passing `key: \"auto\"`) automatically load-balances across healthy non-cooling provider keys on the same model without switching models; pass an explicit `key` only to pin a specific credential. Non-coordinator callers default coordinators (`role: \"coordinator\"`) to `spawn.attach: \"peer\"` (same level via `metadata.peerID`), while coordinators default worker spawns to `spawn.attach: \"parent\"` (attaching workers onto that main session with `coordinatorID` so completions, `roster`, and `talk` route exclusively back to the coordinator).",
        );
    }
    if has_tool(tool_names, "roster") {
        notes.push(
            "- `roster(wait_seconds=..., wait_all=...)`: waits only for active (`status == \"busy\"`) children or newly arrived unread inbox items (`wait_all: true` suppresses staggered per-child wakes until the entire watched wave settles), returning terminal states, `idleReason`, `lastError`, `counts`, `wakeReason`, and `callerInbox`. When non-coordinator parents spawn background workers with nothing else to do, finish your step so background delivery wakes you; coordinators managing non-ACP background workers MUST stay in `roster(wait_seconds=900, wait_all=true, include_completed=false)` across `timeout` wakes until all workers settle.",
        );
    }
    if has_tool(tool_names, "talk") || has_tool(tool_names, "session_write") {
        notes.push(
            "- Peer messaging (`talk` / `session_write`): messages materialize immediately onto the recipient's main timeline (`metadata.source = \"peer\"`) and wake idle recipients automatically (`subagents.siblings.wake`). Respect write/message rate limits (`max_writes_per_min` / `max_messages_per_min`); `session_write` targets descendants only, while `talk` is for peer notes, questions, or answers (`subagent(sessionID=...)` is preferred for launching full follow-up waves).",
        );
    }
    if has_tool(tool_names, "box_write") || has_tool(tool_names, "box_read") {
        notes.push(
            "- Context boxes (`box_*`): `tree`/`session` scopes hold working state for the current session tree, while `scope=\"project\"` persists cross-session project notes (requires `description`, never credentials). Call `box_list` before creating new keys, and store verified concise notes rather than raw dumps.",
        );
    }
    if has_tool(tool_names, "key_health") {
        notes.push(
            "- Credential health (`key_health`): lists active/backup credentials and in-memory cooldowns without exposing secrets; transient transport/rate-limit errors rotate/retry automatically without changing your durable primary key unless `auth` or `quota` is hit.",
        );
    }
    if !notes.is_empty() {
        prompt.push_str("\n## Harness Mechanics & Consequences\n");
        for note in notes {
            prompt.push_str(note);
            prompt.push('\n');
        }
    }
}

/// The two-part system prefix: base prompt, then the builtin instructions.
///
/// Kept for callers that only need the builtins; the runtime uses
/// [`system_prefix`] with the full frozen instruction set.
#[must_use]
pub fn system_parts(
    agent_system: Option<&str>,
    tool_names: &[String],
    directory: &str,
) -> Vec<String> {
    let instructions = instructions::render(&builtin_sources(directory));
    system_prefix(agent_system, tool_names, directory, false, &instructions)
}

/// The two-part system prefix with a frozen instruction prefix.
#[must_use]
pub fn system_prefix(
    agent_system: Option<&str>,
    tool_names: &[String],
    directory: &str,
    has_project_boxes: bool,
    instructions: &str,
) -> Vec<String> {
    // An agent with its own system prompt bypasses
    // `default_system_prompt_with_boxes`, so the project-box note must still be
    // appended here when `<boxes scope="project">` is present at epoch start.
    let base = match agent_system {
        Some(agent) => {
            let mut extra = String::new();
            append_capability_routing(&mut extra, tool_names, has_project_boxes);
            if extra.is_empty() && tool_names.is_empty() {
                agent.to_owned()
            } else {
                let mut combined = agent.trim_end().to_owned();
                if !tool_names.is_empty() {
                    let tools = tool_names.join(", ");
                    let _ = write!(
                        combined,
                        "\n\nAvailable tools: {tools}.\n\
                         - Every tool schema includes an `expectation` contract (`why`, \
                         `expect_seconds`, `intervene_after_seconds`); pass realistic estimates."
                    );
                }
                if !extra.is_empty() {
                    combined.push('\n');
                    combined.push_str(&extra);
                }
                combined
            }
        }
        None => default_system_prompt_with_boxes(tool_names, directory, has_project_boxes),
    };
    if instructions.trim().is_empty() {
        vec![base]
    } else {
        vec![base, instructions.to_owned()]
    }
}
