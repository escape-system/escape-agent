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

/// Build the structured mode + heavy-mode system instruction blocks for a turn.
pub(crate) fn mode_instructions(
    flags: SessionFlags,
    explicit_mode: Option<&str>,
    depth: u32,
    is_primary_root: bool,
    is_primary: bool,
    is_heavy_agent: bool,
) -> Vec<String> {
    let mut blocks = Vec::new();
    let max_depth = flags.complex.effective_max_depth();
    let heavy_worker_note = if flags.heavy.enabled {
        " Use `heavy` for deep whole-file analysis or complex multi-module refactors, `explore` for fast searches, and `builder` for build/test gates."
    } else {
        " Use `explore` for read-only searches and `builder` for build/test gates (`heavy` subagents are currently disabled via flags)."
    };

    if flags.complex.enabled {
        let level = flags.complex.level;
        if is_primary_root {
            if flags.complex.restricts_root_tools() {
                let retained_note = if flags.heavy.primary {
                    " (Primary Heavy Mode is active: you retain `read` in whole-file mode, `glob`, and `grep` for direct inspection; still delegate writes/edits/shells to workers)"
                } else {
                    " Do NOT call direct file or shell tools (`read`, `write`, `edit`, `patch`, `glob`, `grep`, `shell`) yourself"
                };
                blocks.push(format!(
                    "[Execution Flags: Complex Level {level}/4 — {max_depth}-Level Multi-Agent Orchestrator]\n\
                     - Hierarchy depth limit: max_depth = {max_depth} (Root = depth 0; workers reach depth {max_depth}).\n\
                     - You are the Root Primary Orchestrator (depth = 0).{retained_note}.\n\
                     - Preferred pattern for multi-step or multi-worker requests: delegate cleanly to persistent coordinator `agent: \"organizer\"` (defaults to `role: \"coordinator\"`, placed as a `peerID` peer at your level; reuse its `sessionID` across waves if one already exists in your `roster`). State what you want achieved cleanly without calling `key_health` yourself; `organizer` inspects `key_health(include_models=true)`, selects selectable models & healthy keys, attaches worker subagents onto your main session while managing retries/`roster`, and wakes you once with ONE consolidated synthesis.{heavy_worker_note}\n\
                     - Once `organizer` (or background workers) is running, FINISH YOUR STEP cleanly so completion wakes you automatically — do NOT sit in repeated `roster` polling loops from root.\n\
                     - Strict file ownership: Assign disjoint file paths to concurrent subagents. Never spawn a second writer for a file while an earlier writer is still `busy`."
                ));
            } else {
                blocks.push(format!(
                    "[Execution Flags: Complex Level {level}/4 (Assisted) — max_depth = {max_depth}]\n\
                     - Multi-level orchestration is enabled up to depth {max_depth} (`max_depth = {max_depth}`), while direct root tools remain available for rapid checks.\n\
                     - Delegate parallel or multi-module work via `organizer` or worker subagents (`background: true` / `partitions`).{heavy_worker_note}"
                ));
            }
        } else {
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
            blocks.push(format!(
                "[Execution Flags: Complex Level {level}/4 — {max_depth}-Level Hierarchy (current depth = {depth}/{max_depth})]\n\
                 - This session tree runs at Complex Level {level} (`max_depth = {max_depth}`).\n\
                 - {spawn_clause}Use `talk`, `roster(wait_seconds=..., wait_all=true)`, `session_write`, and `digest` quietly without polling loops.\n\
                 - Respect strict file ownership: only modify files assigned to your task, and never spawn `sleep` polling subagents."
            ));
        }
    } else if explicit_mode == Some("basic") || flags.complex.max_depth.is_some() {
        // Only inject basic override notice when explicitly requested or depth-overridden,
        // leaving default sessions untouched (`system = [agent_system, instructions]`).
        if max_depth <= 1 {
            blocks.push(
                "[Execution Flags: Basic — Single-Level Hierarchy]\n\
                 - Hierarchy depth limit: max_depth = 1 (only root depth 0, or a peer coordinator attaching workers onto root, may spawn depth-1 workers; workers cannot spawn depth-2 children)."
                    .to_owned(),
            );
        } else {
            blocks.push(format!(
                "[Execution Flags: Basic — Custom Hierarchy max_depth = {max_depth}]\n\
                 - Hierarchy depth limit: max_depth = {max_depth} (current depth = {depth})."
            ));
        }
    }

    if is_heavy_agent || (is_primary && flags.heavy.primary) {
        let mut heavy_block = String::from("[Heavy Mode Active — Whole-File Deep Execution]\n");
        let _ = writeln!(
            heavy_block,
            "- Your `read` tool automatically returns COMPLETE untruncated files (`whole: true` behavior) without 50 KB / 2,000-line truncation."
        );
        if is_primary && flags.heavy.primary {
            let _ = writeln!(
                heavy_block,
                "- Primary Heavy mode is ON: inspect complete files thoroughly before planning or delegating, and use elevated multi-step depth carefully."
            );
        }
        blocks.push(heavy_block.trim_end().to_owned());
    }

    blocks
}
