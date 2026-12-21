//! Session execution flags resolution (`flags.complex`, `flags.heavy`) and
//! structured mode instructions for root, worker, coordinator, and heavy sessions.

use std::fmt::Write as _;

use escape_config::SessionFlags;

use crate::runtime::Runtime;

fn meta_has_mode(meta: &serde_json::Map<String, serde_json::Value>) -> bool {
    meta.get("subagentMode")
        .or_else(|| meta.get("mode"))
        .and_then(serde_json::Value::as_str)
        .is_some()
        || meta
            .get("flags")
            .and_then(|v| v.get("complex"))
            .and_then(|c| {
                c.get("enabled")
                    .and_then(serde_json::Value::as_bool)
                    .map(|_| ())
                    .or_else(|| {
                        c.get("level")
                            .and_then(serde_json::Value::as_u64)
                            .map(|_| ())
                    })
            })
            .is_some()
}

/// Resolve both [`SessionFlags`] and explicit `"complex"` / `"basic"` mode
/// from already-loaded session metadata and merged config without hitting SQLite.
pub(crate) fn resolve_flags_and_mode_from_parts(
    session_meta: Option<&serde_json::Map<String, serde_json::Value>>,
    root_meta: Option<&serde_json::Map<String, serde_json::Value>>,
    merged: &serde_json::Value,
) -> (SessionFlags, Option<String>) {
    let mut flags = SessionFlags::from_config(merged);
    if let Some(meta) = root_meta {
        flags.apply_metadata_map(meta);
    }
    if let Some(meta) = session_meta {
        flags.apply_metadata_map(meta);
    }
    let flags = flags.normalized();
    if flags.complex.enabled {
        return (flags, Some("complex".to_owned()));
    }
    if session_meta.is_some_and(meta_has_mode)
        || root_meta.is_some_and(meta_has_mode)
        || merged
            .pointer("/subagents/mode")
            .and_then(serde_json::Value::as_str)
            .is_some()
        || merged
            .pointer("/flags/complex/enabled")
            .and_then(serde_json::Value::as_bool)
            .is_some()
        || merged
            .pointer("/flags/complex/level")
            .and_then(serde_json::Value::as_u64)
            .is_some()
    {
        return (flags, Some("basic".to_owned()));
    }
    (flags, None)
}

/// Resolve effective [`SessionFlags`] and explicit mode together using at most
/// one query per unique session id (skipping duplicate reads when `preloaded_*`
/// values are already held by the caller).
pub(crate) async fn session_flags_and_mode(
    runtime: &Runtime,
    session_id: &str,
    preloaded_meta: Option<&serde_json::Map<String, serde_json::Value>>,
    preloaded_root_id: Option<&str>,
) -> (SessionFlags, Option<String>) {
    let store = &runtime.inner.config.store;
    let merged = runtime.inner.config.config.merged();

    let owned_session = if preloaded_meta.is_some() {
        None
    } else {
        store.get_session(session_id).await.ok().flatten()
    };
    let session_meta = preloaded_meta.or_else(|| {
        owned_session
            .as_ref()
            .and_then(|s| s.get("metadata"))
            .and_then(serde_json::Value::as_object)
    });

    let owned_root_id = if preloaded_root_id.is_some() {
        None
    } else {
        Some(
            store
                .session_node(session_id)
                .await
                .ok()
                .flatten()
                .map_or_else(|| session_id.to_owned(), |node| node.root_id),
        )
    };
    let root_id = preloaded_root_id
        .or(owned_root_id.as_deref())
        .unwrap_or(session_id);

    let owned_root = if root_id == session_id {
        None
    } else {
        store.get_session(root_id).await.ok().flatten()
    };
    let root_meta = owned_root
        .as_ref()
        .and_then(|s| s.get("metadata"))
        .and_then(serde_json::Value::as_object);

    resolve_flags_and_mode_from_parts(session_meta, root_meta, &merged)
}

/// Session role used when formatting execution-flag instructions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ModeSessionRole {
    PrimaryRoot,
    PrimaryChild,
    Coordinator,
    CoordinatedWorker,
    Worker,
}

/// Inputs for building structured execution-flag mode instructions.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ModePromptContext<'a> {
    pub flags: SessionFlags,
    pub explicit_mode: Option<&'a str>,
    pub depth: u32,
    pub role: ModeSessionRole,
    pub is_heavy_agent: bool,
    pub can_spawn: bool,
    pub is_harness: bool,
}

/// Build the structured mode + heavy-mode system instruction blocks for a turn.
pub(crate) fn mode_instructions(ctx: ModePromptContext<'_>) -> Vec<String> {
    let mut blocks = Vec::new();
    let max_depth = ctx.flags.complex.effective_max_depth();
    let is_primary_root = ctx.role == ModeSessionRole::PrimaryRoot;
    let is_primary = matches!(
        ctx.role,
        ModeSessionRole::PrimaryRoot | ModeSessionRole::PrimaryChild
    );
    let root_tools_mode = if is_primary_root {
        ctx.flags.effective_root_tools()
    } else {
        escape_config::RootToolsMode::Full
    };
    let primary_heavy_active = is_primary
        && ctx.flags.heavy.primary
        && root_tools_mode != escape_config::RootToolsMode::Orchestrator;

    if ctx.flags.complex.enabled {
        let block = if is_primary_root {
            complex_root_block(ctx, max_depth)
        } else {
            complex_non_root_block(ctx, max_depth)
        };
        blocks.push(block);
    } else if ctx.explicit_mode == Some("basic") || ctx.flags.complex.max_depth.is_some() {
        // Only inject basic override notice when explicitly requested or depth-overridden,
        // leaving default sessions untouched (`system = [agent_system, instructions]`).
        blocks.push(basic_mode_block(max_depth, ctx.depth));
    }

    if ctx.is_heavy_agent || primary_heavy_active {
        blocks.push(heavy_mode_block(ctx, primary_heavy_active));
    }

    blocks
}

fn complex_root_full_block(flags: SessionFlags, level: u8, max_depth: u32) -> String {
    let mut extras = Vec::new();
    if flags.heavy.enabled {
        extras.push("`heavy` handles deep whole-file analysis/refactors");
    } else {
        extras.push("`heavy` subagents are currently disabled via flags");
    }
    if flags.effective_foreman_enabled() {
        extras.push("multi-instance `foreman` handles conveyor build/test/schedule/restart gates");
    } else {
        extras.push("`foreman` is disabled via flags (use `general` workers / `job` conveyor)");
    }
    let organizer_note = if level >= escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL {
        "At Complex Level 4, open a fresh `organizer` per distinct class/phase (research vs implementation vs verification) and hand off via `tree` context boxes."
    } else {
        "`organizer` becomes available at Complex Level 4."
    };
    format!(
        "[Execution Flags: Complex Level {level}/4 (Full Root Tools) — max_depth = {max_depth}]\n\
         - Multi-level orchestration is enabled up to depth {max_depth} (`max_depth = {max_depth}`), while direct root tools remain available.\n\
         - Delegate parallel or multi-module work via worker subagents (`background: true` / `partitions`). `explore` handles fast searches; {}; {organizer_note}\n\
         - Subagent continuation discipline: when any worker fails, hits a stream/cooldown error, or times out, resume that SAME session with `subagent(sessionID=\"<existing_id>\", prompt=\"...\", background=true)` to preserve its context and file reads — never spawn a fresh `(retry)` duplicate. To re-read or forward a completed child's report, call `digest(session_id=\"<existing_id>\")` or ask that same child via `subagent(sessionID=...)` / `talk(to=..., kind=\"question\", request_reply=true)` instead of spawning a forwarding agent.",
        extras.join("; ")
    )
}

fn complex_root_block(ctx: ModePromptContext<'_>, max_depth: u32) -> String {
    let flags = ctx.flags;
    let level = flags.complex.level;
    let root_tools = flags.effective_root_tools();
    let foreman_enabled = flags.effective_foreman_enabled();
    if root_tools == escape_config::RootToolsMode::Full {
        return complex_root_full_block(flags, level, max_depth);
    }
    let mut workers = vec!["`general`", "`explore`"];
    if flags.heavy.enabled {
        workers.push("`heavy`");
    }
    workers.extend(["`ui`", "`docs`"]);
    if foreman_enabled {
        workers.push("`foreman`");
    }
    let worker_pool = workers.join(", ");
    let direct_rule = if level >= escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL {
        format!(
            "At Complex Level {level}, you are the Principal (Müdür) overseeing class `organizer` teachers (Öğretmen) and their worker students (Öğrenci). Open a SEPARATE fresh `subagent(agent=\"organizer\", ...)` per distinct class/phase (e.g. Class A: code reading/research, Class B: implementation/edits, Class C: review/verification) so no single `organizer` bloats its context; pass cross-class state through shared `tree` context boxes (`box_write`/`box_read`). Reuse `subagent(sessionID=\"<organizer_id>\", ...)` ONLY for follow-up waves inside that same class. Do NOT bypass `organizer` by spawning `heavy` or other workers directly from root."
        )
    } else if ctx.is_harness {
        let foreman_hint = if foreman_enabled {
            ", using `foreman` for conveyor/build/test/schedule gates"
        } else {
            " (`foreman` is disabled; use `job`/worker commands)"
        };
        format!(
            "`organizer` requires Complex Level {organizer_level} (currently level {level}); spawn workers directly with `background: true` (serialized on the external ACP harness{foreman_hint}) or enable `/complex {organizer_level}` to open class organizers.",
            organizer_level = escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL
        )
    } else {
        let foreman_hint = if foreman_enabled {
            ", using `foreman` for conveyor/build/test/schedule gates"
        } else {
            " (`foreman` is disabled; use `job`/worker commands)"
        };
        format!(
            "Spawn workers directly (`background: false` or up to 16 parallel calls in one step{foreman_hint}); `organizer` requires Complex Level {organizer_level} (currently level {level}).",
            organizer_level = escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL
        )
    };
    let tool_policy_line = match root_tools {
        escape_config::RootToolsMode::Orchestrator => {
            "- You are the Root Pure Orchestrator (depth = 0, `rootTools = orchestrator`). Direct file, search, `code_intel`, `shell`, `lane`, and mutation tools are DISABLED (`complex_side_effect_denied` for mutations; `complex_orchestrator_tool_denied` for read/search/shell/job mutations). Only orchestration, coordination, context boxes, goals, skills, digest, key health, and read-only `job` (`status`/`list`/`wait`) stay available. Call `key_health(include_models=true)` when helpful to inspect operator `models.notes`, token limits, live quotas, `allowedAgents`, and active `sessionSelections`."
        }
        escape_config::RootToolsMode::Readonly => {
            "- You are the Root Readonly Orchestrator (depth = 0, `rootTools = readonly`). Core read/search/verify/coordinate capabilities stay available directly (`read`, `glob`, `grep`, `code_intel`, `shell`, `job`, `lane`, `subagent`, `roster`, `talk`, `goal_*`, `box_*`, `skill_*`); direct mutation tools (`write`, `edit`, `patch`, `symbol_edit`) are restricted and fail with `reason_code=complex_side_effect_denied` + delegate alternative."
        }
        escape_config::RootToolsMode::Full => unreachable!("handled above"),
    };
    let foreman_line = if foreman_enabled {
        "Multiple `foreman` conveyor supervisors are allowed (per class or lane, no nested `foreman`); `job` lane semaphores serialize shared-target builds and server-wide `restart`/`deploy`."
    } else {
        "`foreman` is disabled in session flags; delegate build/test/verification commands to `general` workers using `job`/`shell`."
    };
    let heavy_note = if flags.heavy.primary && flags.heavy.enabled {
        if root_tools == escape_config::RootToolsMode::Orchestrator {
            format!(
                "\n- Heavy Main preference is active alongside `rootTools = orchestrator` (Complex Level {level}): root does not read files directly, so instruct class `organizer`s to dispatch `heavy` workers for deep whole-file analysis or complex modules."
            )
        } else {
            format!(
                "\n- Heavy Main preference is active alongside `rootTools = readonly` (Complex Level {level}): root gets whole-file `read` access for direct inspection while mutations stay delegated; instruct class `organizer`s to dispatch `heavy` workers for deep multi-module edits."
            )
        }
    } else if flags.heavy.primary {
        format!(
            "\n- Heavy Main whole-file mode applies when `rootTools` allows reads (`full` or `readonly`); at Complex Level {level} with `rootTools = {}`, instruct `organizer` to handle deep reads.",
            root_tools.as_str()
        )
    } else {
        String::new()
    };
    format!(
        "[Execution Flags: Complex Level {level}/4 — {max_depth}-Level Multi-Agent Orchestrator]\n\
         - Hierarchy depth limit: max_depth = {max_depth} (Root = depth 0; workers reach depth {max_depth}).\n\
         {tool_policy_line}\n\
         - Per-class delegation pattern: open a fresh `organizer` (`role: \"coordinator\"`, `peerID` peer at your level) for each distinct class/phase (Class A: research/reading, Class B: implementation/edits, Class C: verification/review) and hand off findings via shared `tree` context boxes (`box_write`/`box_read`). Reuse `subagent(sessionID=\"<organizer_id>\", description=..., prompt=..., background=true)` only for follow-up waves inside that same class (prefer `subagent(sessionID=...)` over `talk` for new work waves so completion wakes root automatically). The runtime owns spawn policy, depth/budget limits, default model and healthy-key selection (same-model rotation, no model fallback), completion watchers, retries, and `roster` waits mechanically; each `organizer` attaches its worker subagents ({worker_pool}) onto your main session and wakes you once with ONE consolidated synthesis. Organizers cannot spawn another organizer. {foreman_line}\n\
         - {direct_rule}\n\
         - Once `organizer` (or background workers) is running, FINISH YOUR STEP cleanly so completion wakes you automatically — do NOT sit in repeated `roster` polling loops from root.\n\
         - Strict file ownership: Assign disjoint file paths to concurrent subagents. Never spawn a second writer for a file while an earlier writer is still `busy`.\n\
         - Subagent continuation discipline: resume failed, timed-out, or incomplete workers/organizers via `subagent(sessionID=\"<existing_id>\", ...)` instead of spawning fresh `(retry)` duplicates, and use `digest(session_id=\"<existing_id>\")` (or `subagent(sessionID=...)` / `talk(kind=\"question\", request_reply=true)`) to retrieve completed reports instead of spawning a forwarding agent.\n\
         - Context boxes (`box_write`) are for concise shared architecture specs, API contracts, and class handoff notes — do NOT write full source code files into context boxes only to spawn subagents to copy them to disk.{heavy_note}"
    )
}

fn complex_non_root_block(ctx: ModePromptContext<'_>, max_depth: u32) -> String {
    let level = ctx.flags.complex.level;
    let depth = ctx.depth;
    let spawn_clause = if ctx.can_spawn && depth < max_depth {
        format!(
            "You may spawn child subagents (up to depth {max_depth}; next child depth = {}) to parallelize subtasks. Use `talk`, `roster(wait_seconds=..., wait_all=true, include_completed=false)`, `session_write`, and `digest` quietly without polling loops.",
            depth + 1
        )
    } else if !ctx.can_spawn {
        "This agent executes leaf tasks directly with its assigned tools (spawning children is disabled on this role). Use `talk` only if you need clarification from your parent/coordinator."
            .to_owned()
    } else {
        format!(
            "You are at the leaf depth (depth {depth}/{max_depth}); execute your assigned task directly using your tools."
        )
    };
    let worker_discipline = if ctx.can_spawn
        && ctx.role == ModeSessionRole::Worker
        && depth < max_depth
        && level >= escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL
    {
        let conveyor_hint = if ctx.flags.effective_foreman_enabled() {
            "compile/lint/test/conveyor pipelines to `foreman`"
        } else {
            "compile/lint/test pipelines via `job`/`shell` (`foreman` is disabled)"
        };
        format!(
            "\n- Because you are running without a coordinator in Complex Level {level}, do NOT grind through broad exploration or repeated `shell` build/test commands alone: open persistent coordinator `agent: \"organizer\"` (or delegate searches to `explore` and {conveyor_hint}) when the task spans multiple files or verification cycles."
        )
    } else if ctx.can_spawn && ctx.role == ModeSessionRole::Worker && depth < max_depth {
        let conveyor_hint = if ctx.flags.effective_foreman_enabled() {
            "compile/lint/test/conveyor pipelines to `foreman`, "
        } else {
            ""
        };
        format!(
            "\n- Because you are running without a coordinator at Complex Level {level}, delegate searches to `explore`, {conveyor_hint}and parallel code work to worker subagents; `organizer` requires Complex Level {}.",
            escape_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL
        )
    } else {
        String::new()
    };
    format!(
        "[Execution Flags: Complex Level {level}/4 — {max_depth}-Level Hierarchy (current depth = {depth}/{max_depth})]\n\
         - This session tree runs at Complex Level {level} (`max_depth = {max_depth}`).\n\
         - {spawn_clause}\n\
         - Respect strict file ownership: only modify files assigned to your task, and never spawn `sleep` polling subagents.{worker_discipline}"
    )
}

fn basic_mode_block(max_depth: u32, depth: u32) -> String {
    if max_depth <= 1 {
        "[Execution Flags: Basic — Single-Level Hierarchy]\n\
         - Hierarchy depth limit: max_depth = 1 (only root depth 0, or a peer coordinator attaching workers onto root, may spawn depth-1 workers; workers cannot spawn depth-2 children)."
            .to_owned()
    } else {
        format!(
            "[Execution Flags: Basic — Custom Hierarchy max_depth = {max_depth}]\n\
             - Hierarchy depth limit: max_depth = {max_depth} (current depth = {depth})."
        )
    }
}

fn heavy_mode_block(ctx: ModePromptContext<'_>, primary_heavy_active: bool) -> String {
    let is_heavy_agent = ctx.is_heavy_agent;
    let is_coordinated = ctx.role == ModeSessionRole::CoordinatedWorker;
    let foreman_enabled = ctx.flags.effective_foreman_enabled();
    let mut heavy_block = String::from("[Heavy Mode Active — Whole-File Deep Execution]\n");
    let _ = writeln!(
        heavy_block,
        "- Your `read` tool automatically returns COMPLETE untruncated files (`whole: true` behavior) without 50 KB / 2,000-line truncation."
    );
    if primary_heavy_active {
        let _ = writeln!(
            heavy_block,
            "- Primary Heavy mode is ON: inspect complete files thoroughly before planning or delegating, and use elevated multi-step depth carefully."
        );
    }
    if is_heavy_agent {
        if is_coordinated {
            let delegate_hint = if foreman_enabled {
                "let your coordinator dispatch `foreman` (or use `foreman`/`job` only when verification was explicitly assigned to you)"
            } else {
                "let your coordinator assign verification (`foreman` is disabled in session flags; use `job` only when verification was explicitly assigned to you)"
            };
            let _ = writeln!(
                heavy_block,
                "- Coordinated Heavy worker discipline: inspect files with `read`, `code_intel`, `glob`, and `grep` (never `shell` for reading/searching), and avoid ad-hoc `shell` build/test loops — {delegate_hint}."
            );
        } else {
            let delegate_hint = if foreman_enabled {
                "delegate workspace compile/lint/test gates to `foreman` (when available) or `job`"
            } else {
                "run workspace compile/lint/test gates through the `job` conveyor (`foreman` is disabled in session flags)"
            };
            let _ = writeln!(
                heavy_block,
                "- Use `read`, `code_intel`, `glob`, and `grep` for inspection instead of `shell` file/search commands, and {delegate_hint} instead of repeated ad-hoc `shell` runs."
            );
        }
    }
    heavy_block.trim_end().to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn meta_has_mode_ignores_null_fields() {
        let meta = json!({
            "flags": { "complex": { "enabled": null, "level": null } }
        });
        let map = meta.as_object().unwrap();
        let (flags, mode) = resolve_flags_and_mode_from_parts(Some(map), None, &json!({}));
        assert!(!flags.complex.enabled);
        assert_eq!(mode, None);
    }

    #[test]
    fn mode_instructions_omit_spawn_prompts_when_non_spawner_or_harness() {
        let mut flags = SessionFlags::default();
        flags.complex.enabled = true;
        flags.complex.level = 2;

        // Non-spawner explore/builder at depth 1 must not be told to spawn children or open organizer.
        let blocks = mode_instructions(ModePromptContext {
            flags,
            explicit_mode: Some("complex"),
            depth: 1,
            role: ModeSessionRole::Worker,
            is_heavy_agent: false,
            can_spawn: false,
            is_harness: false,
        });
        assert_eq!(blocks.len(), 1);
        assert!(blocks[0].contains("spawning children is disabled"));
        assert!(!blocks[0].contains("open persistent coordinator"));

        // ACP harness root must not recommend `background: false`.
        let root_blocks = mode_instructions(ModePromptContext {
            flags,
            explicit_mode: Some("complex"),
            depth: 0,
            role: ModeSessionRole::PrimaryRoot,
            is_heavy_agent: false,
            can_spawn: true,
            is_harness: true,
        });
        assert!(!root_blocks[0].contains("background: false"));
        assert!(root_blocks[0].contains("background: true"));
    }
}
