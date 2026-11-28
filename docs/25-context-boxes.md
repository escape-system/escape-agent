# 25 — Context boxes

Context boxes are durable, explicitly authored stores of working and project
knowledge (`scope = 'tree' | 'session' | 'project'`). They exist both because
compaction used to *replace* history with summary chains (telephone-game fact
erosion) and to replace the retired auto-injected `oc-memory` store (removed in
migration `0015_context_box_project_and_reset_memory`) with explicit, scoped,
secret-checked boxes whose **contents are never silently pushed** into prompts.

Instead, every prompt renders only metadata indices — and `project`-scoped boxes
are advertised **only to the root session at initial epoch start** so the main
model explicitly chooses whether to read a project box (`box_read` /
`box_search` / `box_list`) rather than having stale prose forced into every step
or subagent.

## Scopes

| Scope | Key uniqueness | Lifetime & isolation | Requirements |
|---|---|---|---|
| `tree` | `(root_id, key)` | Shared across the session tree (`session_v2.root_id`); survives subtree compaction if `stable`, expires on subtree compaction if `temporary` | `root_id` required |
| `session` | `(root_id, owner_session, key)` | Private to one session; deleted when that session is deleted | `owner_session` required |
| `project` | `(project_id, key)` (partial unique index) | Persisted per `project_id`; strictly isolated across projects; `root_id = NULL` so boxes survive session deletion | `kind = "stable"`, non-empty `description`, secret-checked (`oc_store::ensure_no_secret`) |

## Compaction policy

Compaction runs when asked:

- the user (`/compact`, `/compress`, `POST /api/session/:sid/compact`), or
- the main agent through the `compact_context` tool, or
- the observer repair `compact_context`, or
- the provider rejects a request for context overflow (recovery, not policy), or
- threshold compaction when `compaction.auto: true` or `compaction.ceiling_tokens` is set (`estimate >= ceiling − buffer`).

The summary request carries the current `tree`/`session` box index and is
instructed to reference box keys instead of restating stable content.

## Data model

Rebuilt in migration `0015_context_box_project_and_reset_memory` (which also
dropped legacy `memory`, `memory_fts`, and `memory_fts_*` triggers):

```sql
CREATE TABLE context_box (
  id            TEXT PRIMARY KEY,          -- box_…
  root_id       TEXT REFERENCES session_v2(id) ON DELETE CASCADE,
  owner_session TEXT,                      -- nullable when project box survives session delete
  project_id    TEXT REFERENCES project(id) ON DELETE CASCADE,
  scope         TEXT NOT NULL DEFAULT 'tree'
                CHECK (scope IN ('tree', 'session', 'project')),
  key           TEXT NOT NULL,             -- [a-z0-9._-]{1,64}
  title         TEXT,
  description   TEXT,
  kind          TEXT NOT NULL,             -- stable | temporary
  tags          TEXT NOT NULL DEFAULT '[]',
  content       TEXT NOT NULL,
  revision      INTEGER NOT NULL DEFAULT 1,
  time_created  INTEGER NOT NULL,
  time_updated  INTEGER NOT NULL,
  time_expired  INTEGER,
  deleted       INTEGER NOT NULL DEFAULT 0
);
```

- Database `CHECK` and partial unique indices (`context_box_tree_key_uniq`,
  `context_box_session_key_uniq`, `context_box_project_key_uniq`, and
  `context_box_project_live_idx`) enforce strict per-scope invariants.
- `project`-scoped boxes reject empty/whitespace `description` values, reject
  `kind = "temporary"`, and run `oc_store::ensure_no_secret` on `key`, `title`,
  `description`, `tags`, and `content` before persisting.
- Wire shape (`id`, `rootID`, `ownerSession`, `projectID`, `scope`, `key`,
  `title`, `description`, `kind`, `tags`, `revision`, `size`, `timeCreated`,
  `timeUpdated`, `timeExpired`). Optional fields are omitted when absent, never
  `null`.
- Limits: store rejects content above 262,144 characters; `box_write` caps at
  60,000; `box_read` returns at most 20,000 characters per call with
  `offset`/`limit` chunking. Indices list at most 100 boxes.

## Kinds and compaction

| Kind | Survives compaction | Visible in the index |
|---|---|---|
| `stable` | yes (`tree`, `session`, `project`) | yes |
| `temporary` | no (`tree`/`session` only; gets `timeExpired`; never allowed on `project`) | no, unless `include_expired` |

A successful compaction stamps `time_expired` on every live `temporary` box of
the compacting subtree (the session plus its descendants) after the `completed`
compaction row commits and before `session.compaction.ended` is published.

## Prompt integration & intra-turn refresh

1. **Project boxes (`oc/project-boxes`, root initial epoch ONLY)**:
   - Queried only for root sessions (`depth == 0`) at initial actor epoch start
     (`InstructionSet::new`), rendered as:
     ```
     <boxes scope="project" project="proj_…">
     - [project] build-notes (142 chars) — cargo lane lock gotchas
     </boxes>
     ```
   - Never renders `content`, never auto-injected into subagents (`depth > 0`),
     and never emits per-step `<system-reminder>` tail spam when created/updated/deleted
     mid-epoch (`InstructionSet::epoch_supplement` only tracks `oc/boxes` and `oc/goal`).
     Deleting a pinned project box unpins `oc/project-boxes` immediately before the
     next provider call.
2. **Working boxes (`oc/boxes`, `tree` + `session`)**:
   - Ordered before `oc/goal`; renders key, kind, scope, size, description/title
     (never `content`).
   - Mid-epoch updates to `tree`/`session` boxes (or goals) emit deltas through
     `InstructionSet::epoch_supplement` and update `session.instructions.updated`.
3. **Intra-turn refresh (`run_steps`)**:
   - Mid-turn mutations from `box_*` / `goal_*` tools, mid-turn `promote_steers`,
     and mid-turn compactions immediately refresh `turn.system` and
     `turn.epoch_supplement` before the next LLM step inside the same turn so
     changes are never stale until the next user prompt.

## Tools

| Tool | Action | Resource | Behaviour |
|---|---|---|---|
| `box_list` | `box:read` | `*`, then per key | Index of boxes (`scope?`, `kind?`, `include_expired?`) |
| `box_read` | `box:read` | box key | Chunked content with size notice (`scope?`) |
| `box_search` | `box:read` | `*`, then per key | Substring/tag search over live boxes (`scope?`, `query?`, `tags?`) |
| `box_write` | `box:write` | box key | Create/update/append (`scope?` `tree`/`session`/`project`, `expected_revision?`) |
| `box_edit` | `box:write` | box key | Search/replace edit with optimistic concurrency (`expected_revision?`) |
| `box_meta` | `box:write` | box key | Update metadata (`title`, `description`, `kind`, `tags`, `scope?`) |
| `box_delete` | `box:write` | box key | Soft delete (`scope?`) |
| `compact_context` | `compaction` | `*` | Enqueue a `manual` compaction for the next boundary |

- `box_list` and `box_search` filter each candidate row through `box:read:<key>`,
  dropping denied rows from text, metadata, and counts while treating `ask` as
  readable in listings (raising the ask only on `box_read`).
- Project boxes (`scope = "project"`) are also manageable via HTTP
  (`GET/POST /api/experimental/boxes`, `DELETE /api/experimental/boxes/:id`) and
  the Settings UI `Project Boxes` tab (`?tab=boxes`, with `?tab=memory`
  redirecting there for compatibility).

## Permissions

Actions are `box:read` and `box:write` with the box key as resource:

| Agent | `box:read` | `box:write` |
|---|---|---|
| `engineer` (and other primaries) | allow | allow |
| `general` | allow | allow |
| `explore` | allow | deny (`deny("*","*")`) |
| `architect`, `review`, `ui`, `docs` | allow | allow |

## Failure and durability

- Box writes commit inside SQLite's writer thread with transactional revision
  bumping and secret checks before returning success.
- Session deletion deletes owned `session`-scoped boxes while leaving `tree`
  (for other root members) and `project` boxes untouched (`owner_session`
  cleared cleanly).
