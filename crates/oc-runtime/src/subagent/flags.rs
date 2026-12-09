//! Session execution flags resolution (`flags.complex`, `flags.heavy`) and
//! structured mode instructions for root, worker, coordinator, and heavy sessions.

use std::fmt::Write as _;

use oc_config::SessionFlags;

use crate::runtime::Runtime;

/// Resolve effective [`SessionFlags`] for `session_id` by combining merged config
/// defaults, root session metadata, and the session's own metadata (with local
/// session overrides winning over root, and structured `flags` winning over
/// legacy `subagentMode` / `maxDepth`).
pub(crate) async fn session_flags(runtime: &Runtime, session_id: &str) -> SessionFlags {
    let store = &runtime.inner.config.store;
    let merged = runtime.inner.config.config.merged();
    let mut flags = SessionFlags::from_config(merged);

    let root_id = store
        .session_node(session_id)
        .await
        .ok()
        .flatten()
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);

    if root_id != session_id
        && let Ok(Some(root_session)) = store.get_session(&root_id).await
        && let Some(meta) = root_session.get("metadata")
    {
        flags.apply_metadata(meta);
    }
    if let Ok(Some(session)) = store.get_session(session_id).await
        && let Some(meta) = session.get("metadata")
    {
        flags.apply_metadata(meta);
    }
    flags.normalized()
}

/// Resolve legacy `"complex"` / `"basic"` string for compatibility callers.
/// Returns `None` when neither config nor session metadata explicitly set a mode
/// so `subagents.max_depth` config defaults stay intact.
pub(crate) async fn session_subagent_mode(runtime: &Runtime, session_id: &str) -> Option<String> {
    let flags = session_flags(runtime, session_id).await;
    if flags.complex.enabled {
        return Some("complex".to_owned());
    }
    let store = &runtime.inner.config.store;
    let merged = runtime.inner.config.config.merged();
    let root_id = store
        .session_node(session_id)
        .await
        .ok()
        .flatten()
        .map_or_else(|| session_id.to_owned(), |node| node.root_id);

    let meta_has_mode = |meta: &serde_json::Value| {
        meta.get("subagentMode")
            .and_then(serde_json::Value::as_str)
            .is_some()
            || meta
                .get("mode")
                .and_then(serde_json::Value::as_str)
                .is_some()
            || meta.pointer("/flags/complex/enabled").is_some()
            || meta.pointer("/flags/complex/level").is_some()
    };

    if let Ok(Some(session)) = store.get_session(session_id).await
        && session.get("metadata").is_some_and(meta_has_mode)
    {
        return Some("basic".to_owned());
    }
    if root_id != session_id
        && let Ok(Some(root_session)) = store.get_session(&root_id).await
        && root_session.get("metadata").is_some_and(meta_has_mode)
    {
        return Some("basic".to_owned());
    }
    if merged
        .pointer("/subagents/mode")
        .and_then(serde_json::Value::as_str)
        .is_some()
        || merged.pointer("/flags/complex/enabled").is_some()
        || merged.pointer("/flags/complex/level").is_some()
    {
        return Some("basic".to_owned());
    }
    None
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
    let root_restricted = is_primary_root && ctx.flags.complex.restricts_root_tools();
    let primary_heavy_active = is_primary && ctx.flags.heavy.primary && !root_restricted;

    if ctx.flags.complex.enabled {
        let block = if is_primary_root {
            complex_root_block(ctx.flags, max_depth)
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
        blocks.push(heavy_mode_block(ctx.is_heavy_agent, primary_heavy_active));
    }

    blocks
}

fn complex_root_block(flags: SessionFlags, max_depth: u32) -> String {
    let level = flags.complex.level;
    if !flags.complex.restricts_root_tools() {
        let assisted_worker_note = if flags.heavy.enabled {
            " `organizer` can dispatch `heavy` for deep whole-file analysis/refactors, `explore` for fast searches, and `builder` for build/test gates."
        } else {
            " `organizer` can dispatch `explore` for read-only searches and `builder` for build/test gates (`heavy` subagents are currently disabled via flags)."
        };
        return format!(
            "[Execution Flags: Complex Level {level}/4 (Assisted) — max_depth = {max_depth}]\n\
             - Multi-level orchestration is enabled up to depth {max_depth} (`max_depth = {max_depth}`), while direct root tools remain available for rapid checks.\n\
             - Delegate parallel or multi-module work via `organizer` or worker subagents (`background: true` / `partitions`).{assisted_worker_note}"
        );
    }
    let worker_pool = if flags.heavy.enabled {
        "`general`, `explore`, `heavy`, `ui`, `docs`, `builder`"
    } else {
        "`general`, `explore`, `ui`, `docs`, `builder`"
    };
    let direct_rule = if level >= 3 {
        format!(
            "At Complex Level {level}, ALWAYS open or reuse persistent coordinator `agent: \"organizer\"` for investigation, coding, refactoring, and verification tasks — do NOT bypass `organizer` by spawning `heavy` or other workers directly from root."
        )
    } else {
        "For small single-focus tasks you may spawn a worker directly (`background: false` or up to 16 parallel calls in one step, using `builder` for build/test gates); for multi-step, investigative, or multi-file tasks, delegate to `agent: \"organizer\"` first.".to_owned()
    };
    let heavy_note = if flags.heavy.primary && flags.heavy.enabled {
        format!(
            "\n- Heavy Main preference is active alongside strict Complex Level {level}: root file/search/edit/shell tools remain disabled to preserve orchestration; instruct `organizer` to dispatch `heavy` workers for deep whole-file analysis or complex modules."
        )
    } else if flags.heavy.primary {
        format!(
            "\n- Heavy Main whole-file mode applies only in Basic or Complex Level 1; at Complex Level {level} root stays strictly an orchestrator without direct file/shell tools."
        )
    } else {
        String::new()
    };
    format!(
        "[Execution Flags: Complex Level {level}/4 — {max_depth}-Level Multi-Agent Orchestrator]\n\
         - Hierarchy depth limit: max_depth = {max_depth} (Root = depth 0; workers reach depth {max_depth}).\n\
         - You are the Root Primary Orchestrator (depth = 0). Do NOT call direct file, search, edit, or shell tools (`read`, `write`, `edit`, `patch`, `symbol_edit`, `glob`, `grep`, `code_map`, `shell`, `lane`) yourself.\n\
         - Preferred pattern: delegate cleanly to persistent coordinator `agent: \"organizer\"` (defaults to `role: \"coordinator\"`, placed as a `peerID` peer at your level; reuse its `sessionID` across waves if one already exists in your `roster`). State what you want achieved cleanly without calling `key_health` yourself; `organizer` inspects `key_health(include_models=true)`, selects selectable models & healthy keys, attaches worker subagents ({worker_pool}) onto your main session while managing retries/`roster`, and wakes you once with ONE consolidated synthesis.\n\
         - {direct_rule}\n\
         - Once `organizer` (or background workers) is running, FINISH YOUR STEP cleanly so completion wakes you automatically — do NOT sit in repeated `roster` polling loops from root.\n\
         - Strict file ownership: Assign disjoint file paths to concurrent subagents. Never spawn a second writer for a file while an earlier writer is still `busy`.\n\
         - Context boxes (`box_write`) are for concise shared architecture specs, API contracts, and status notes — do NOT write full source code files into context boxes only to spawn subagents to copy them to disk.{heavy_note}"
    )
}

fn complex_non_root_block(ctx: ModePromptContext<'_>, max_depth: u32) -> String {
    let level = ctx.flags.complex.level;
    let depth = ctx.depth;
    let spawn_clause = if depth < max_depth {
        format!(
            "You may spawn child subagents (up to depth {max_depth}; next child depth = {}) to parallelize subtasks. ",
            depth + 1
        )
    } else {
        format!(
            "You are at the leaf depth (depth {depth}/{max_depth}); execute your assigned task directly using your tools. "
        )
    };
    let worker_discipline = if ctx.role == ModeSessionRole::Worker && depth < max_depth {
        format!(
            "\n- Because you are running without a coordinator in Complex Level {level}, do NOT grind through broad exploration or repeated `shell` build/test commands alone: open persistent coordinator `agent: \"organizer\"` (or delegate searches to `explore` and compile/lint/test commands to `builder`) when the task spans multiple files or verification cycles."
        )
    } else if ctx.role == ModeSessionRole::CoordinatedWorker && ctx.is_heavy_agent {
        "\n- Coordinated Heavy worker discipline: inspect files with `read`, `code_map`, `glob`, and `grep` (never `shell` for reading/searching), and avoid ad-hoc `shell` build/test loops — let your coordinator dispatch `builder` (or use `builder`/`lane` only when verification was explicitly assigned to you).".to_owned()
    } else {
        String::new()
    };
    format!(
        "[Execution Flags: Complex Level {level}/4 — {max_depth}-Level Hierarchy (current depth = {depth}/{max_depth})]\n\
         - This session tree runs at Complex Level {level} (`max_depth = {max_depth}`).\n\
         - {spawn_clause}Use `talk`, `roster(wait_seconds=..., wait_all=true)`, `session_write`, and `digest` quietly without polling loops.\n\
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

fn heavy_mode_block(is_heavy_agent: bool, primary_heavy_active: bool) -> String {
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
        let _ = writeln!(
            heavy_block,
            "- Use `read`, `code_map`, `glob`, and `grep` for inspection instead of `shell` file/search commands, and delegate workspace compile/lint/test gates to `builder` (when available) or `lane` instead of repeated ad-hoc `shell` runs."
        );
    }
    heavy_block.trim_end().to_owned()
}
