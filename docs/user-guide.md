# User guide

How a session behaves in Escape Agent 0.13.1. Design contracts live in the numbered specs; this page is the operator view.

## Agents

| Id | Role | Notes |
|---|---|---|
| `engineer` | Primary, default | Implements changes |
| `architect` | Primary | Design notes under `docs/`; no code edits |
| `review` | Primary | Read-only diff review and build gates |
| `general` | Subagent, default child | Full tools |
| `explore` | Subagent | Read-only search and navigation |
| `ui` | Subagent | Owns `ui/**` and `web/**` |
| `docs` | Subagent | Owns `docs/**`, `README.md`, `AGENTS.md` |
| `organizer` | Coordinator peer | Complex L4 only; no direct `shell`/edit tools |
| `foreman` | Coordinator | Job conveyor manager; does not edit source |
| `heavy` | Subagent | Whole-file untruncated reads; `flags.heavy.enabled` |

Hidden system agents: `compaction`, `title`, `summary`.

Legacy aliases still resolve: `build` → `engineer`, `plan` → `architect`, `reviewer` → `review`, `builder` → `foreman`.

## Complex levels

Session flags: `GET`/`PUT /api/session/{sid}/flags`, the header control, and slash commands `/basic`, `/complex`, `/heavy`.

`flags.complex.level` is `0..=4`. Tree `maxDepth` is `level + 1`.

| Level | Typical `rootTools` | What changes |
|---|---|---|
| Basic / L0 | `full` | Direct tools on the primary session |
| L1 | `full` | Deeper tree |
| L2–L3 | `readonly` | Primary mutations (`write`/`edit`/`patch`/`symbol_edit`) denied with `complex_side_effect_denied` |
| L4 | `orchestrator` | Organizer allowed; primary direct read/search/shell/lane/job-mutate denied with `complex_orchestrator_tool_denied` |

`flags.rootTools` can be set to `full`, `readonly`, or `orchestrator` explicitly.

## Organizer

Organizer is a persistent coordinator placed as a **peer** of the caller (`role: "coordinator"`, `metadata.peerID`). At the root it sits at depth 0 beside the primary session.

Opening or continuing organizer requires `flags.complex.enabled && level >= 4`. Below that the spawn is denied with `organizer_level_required`. Organizer cannot nest (`organizer_nesting_denied`).

Typical flow:

1. Open a session and set Complex **L4** in the flags control.
2. Ask the primary agent to call `subagent` with `agent: "organizer"`.
3. Organizer inspects `key_health`, assigns models/keys, and spawns workers onto the main session (`metadata.coordinatorID`).
4. Completions return to organizer; organizer delivers one synthesis to its peer.
5. Open the **Subagents** drawer to see the coordinator row.

Organizer model resolution (no fallback hops): `agent.organizer.model` → `subagents.agents.organizer.model` → `models.chains.organizer[0]` → `subagents.default_model` → parent model.

See the [organizer demo](../README.md#english) and [05-subagents.md](05-subagents.md).

## Foreman and jobs

`foreman` supervises `escape-jobs`: queue depth, hold/release, merge, split, timers, dependencies, serialized CI gates, and safe self-restart. It is gated by `flags.foreman.enabled` (auto: off in Basic/L0, on in L1–L4). Denial: `foreman_disabled`. Foreman cannot nest (`foreman_nesting_denied`). Workers cannot address foreman directly (`foreman_direct_denied`).

Job kinds include command, prompt, restart, and deploy. Shared-target builds and `restart`/`deploy` serialize on lane semaphores.

Details: [33-jobs.md](33-jobs.md).

## Heavy

`flags.heavy.enabled` allows `heavy` children. `flags.heavy.primary` promotes the primary session to whole-file untruncated `read` when direct tools are active (Basic or Complex L1). At Complex L2+ the organizer is hinted to dispatch `heavy` workers.

## Subagent tree UI

In a session, the header **Subagents** control opens `[data-component="session-agent-tree"]`. The tree shows role, status, and model. `treeWorking` is true when the root or any peer/child/retry is busy. Interrupt applies to the full tree.

Sibling talk is default-deny unless the spawn grants `allow_peers` (`peer_messaging_denied`).

## Session Audit

`GET /api/session/{sid}/audit` and the UI dialog report, on demand: policy denials, verification state, background waits, observer repairs, job lock waits, step/token/context usage, resources, and threshold warnings.

## Workspace manifest and Safe deploy

Optional `.escape-agent/workspace.json` declares repo roots, verification recipes, protected/live paths, services, health/restart hooks, and budgets. Ordinary tools cannot write live/protected/DB paths (`live_path_protected`). Deploy may write them.

Safe deploy: `JobKind::Deploy`, `POST /api/job/deploy`, CLI `job` action `deploy`. Staged build/copy, digest check, atomic same-filesystem swap with backup, health gate, post-deploy verification, rollback, boot crash recovery. Live SQLite DB/WAL/SHM files are left untouched.

Details: [34-mission-runtime.md](34-mission-runtime.md).

## Observer and goals

When the observer is enabled, it watches terse flight strips and can repair the smallest affected unit. Goal completion inspects tree-wide mutations against linked verification jobs. Follow-ups on a terminal goal reopen a runnable epoch.

Details: [08-goals-observer.md](08-goals-observer.md).

## Settings

Settings tabs used in the demos:

- **Providers** — connect Fireworks AI and other catalogs
- **Models** — default model, organizer model, hidden/favorites/notes
- **Observer** — enablement and observer model
- **Subagents** — default child model, depth, sibling messaging

`models.favorites` and `models.chain` only reorder picker rows.

## Permissions

Default effect is allow. Catastrophic shell guards and credential-store paths stay enforced. Config: [14-config-permissions.md](14-config-permissions.md).
