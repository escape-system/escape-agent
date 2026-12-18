# 06 — Legacy Permanent Memory (Retired)

The standalone `oc-memory` crate, `memory` / `memory_fts` SQLite tables, `memory_*` agent tools, `<memory>` prompt auto-injection, turn-end `auto_scribe`, and `/api/experimental/memory` routes have been **removed** and reset cleanly in migration `0015_context_box_project_and_reset_memory`.

Cross-session and in-session durable knowledge are now unified under **Context Boxes** ([25 — Context boxes](25-context-boxes.md)) with three explicit scopes:

- `tree`: session-tree shared working context (`stable` survives compaction; `temporary` expires on subtree compaction).
- `session`: session-private working context (deleted on session removal).
- `project`: cross-session durable project knowledge (`project_id`-isolated, `kind = "stable"`, required non-empty `description`, secret-checked, survives session deletion).

Why auto-injected memory was replaced:

- Scribe-extracted `<memory>` snippets lacked explicit scoping and could repeatedly re-inject stale or inaccurate claims across turns and subagents.
- Instead of injecting memory content or emitting per-step reminders, only the root session's initial epoch prefix receives `<boxes scope="project" project="...">` listing `[project] {key} ({size} chars) — {description}`. The main model chooses on demand whether to inspect or search project boxes with `box_read` / `box_search` / `box_list`.

Subagent `digest` continues to use `ScribeModel` directly in `escape-runtime` (wired by `escape-cli`), independent of any memory store. Legacy `"memory"` top-level keys in `opencode.json` are accepted and ignored for backwards config compatibility.
