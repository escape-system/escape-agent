# AGENTS.md — escape-agent

> [!IMPORTANT]
> **Escape Agent v2** — All 18 workspace crates are named `escape-*` (`crates/escape-*`), binary is `escape-agent`, env vars are `ESCAPE_*`, HTTP headers are `x-escape-*`, canonical config is `~/.config/escape-agent/escape.jsonc` (project `.escape-agent/`), and `opencode-go` / `opencode` (Zen) LLM providers remain supported as external inference providers. Default permissions are `Effect::Allow`, builtin `shell_search_builtin_deny` is replaced by live `permissions_policy.shell_search_policy` (default `"allow"`), and `tools.search.{include_gitignored,include_hidden}` default to `true` across `glob`, `grep`, and `/api/fs/find`. `ConfigService` hot-reloads atomically (`RwLock<Arc<ConfigSnapshot>>` + 1.5s polling watcher + SSE `config.updated`) via `GET /api/config/{state,schema,raw,history}`, `PATCH /api/config`, `PUT /api/config/raw`, `POST /api/config/{reload,reset,rollback,migrate-legacy,evaluate}` with zero restart. Web UI lives at `ui/app` (`@escape/*`).

Read `docs/README.md` and `docs/17-interfaces.md` before touching code. The
design is documented first; code follows the docs. Windows compatibility
contracts (paths, shells/process trees, `.cmd`/PATHEXT shims, AGY installer,
blocking `windows-latest` CI leg) are in `docs/35-windows-compatibility.md`.

## Invariants

- Wire compatibility is defined by `../opencode/packages/client/src/promise/generated/types.ts`
  and `../opencode/packages/protocol/openapi.json`. When prose disagrees, the
  generated types win and the doc is fixed.
- Optional JSON fields are omitted, never `null`. Timestamps are epoch ms. IDs
  are prefixed opaque strings (`ses_`, `msg_`, `evt_`).
- `models.chain` / `models.chains.<role>` are a routing **preference order**,
  never a visibility filter. Chat-picker visibility is
  `!models.hidden[ref] && providerConnected`; the chain and `models.favorites`
  only reorder rows. `models.notes[ref]` is the only editable note.
- No stubs, `todo!()`, fake success, or placeholder behavior. A missing feature
  is reported, not faked.
- `unsafe_code` is forbidden workspace-wide. If FFI is ever required, it gets a
  dedicated crate and a safety proof.
- Every provider may hold several credentials; rotation happens per key on the
  same model and never surfaces as a model fallback. Provider key material never
  enters the config document or a log line. The primary-key pointer is durable
  (`credential.active`); per-key cooldowns are in-memory and reset on restart.
- Every durable boundary must survive kill -9; terminal events are published
  only after commit.
- Peer messages are materialized into the transcript at enqueue time (never
  only in the inbox), and one compaction run emits exactly one
  started→ended|failed pair whose `trigger` is the authoritative cause.
- Performance budgets in `docs/15-performance.md` are release gates.

## Workspace

| Crate | Phase | State |
|---|---|---|
| `escape-types` | 1/2 | wire model, typed event payloads |
| `escape-alloc` | 1 | global allocator wrapper (`yimalloc`) |
| `escape-store` | 1 | SQLite schema/repos/event log/seq; migrations 0019–0021 + deploy/audit repos |
| `escape-config` | 1 | discovery/JSONC/merge/permissions/agents; workspace manifest |
| `escape-llm` | 2 | catalog + OpenAI/Anthropic/Gemini streaming |
| `escape-antigravity` | 3 | Antigravity OAuth, multi-account pool, Cloud Code gateway, transforms; ACP control-plane & isolated multi-profile pool (`acp/`, ToS-safe path) |
| `escape-tools` | 2 | read/write/edit/patch/glob/grep/shell |
| `escape-mcp` | 3 | stdio + streamable HTTP client, tools/resources |
| `escape-lsp` | 3 | supervisor, diagnostics, tool operations |
| `escape-plugin` | 3 | native host + JS sidecar bridge |
| `escape-runtime` | 2 | session actors, turn loop, prompt assembly; mission ledger, capability PDP, verification, deploy executor, audit |
| `escape-observer` | 4 | expectations, observer, goals, progress-aware repair |
| `escape-subagents` | 4 | session-tree policy: spawn limits, sibling messages, model resolution |
| `escape-jobs` | 4 | job conveyor belt: classifier, timers/cron/deps, merge/split/hold, self-restart, semaphore concurrency; `DeployRunner` seam + budget preflight |
| `escape-server` | 1 | axum routes, SSE, auth, static |
| `escape-cli` | 1 | `escape-agent serve`, service registration |
| `escape-pty` | 3 | upstream `process-daemon` port |
| `escape-testkit` | 1 | fake SSE provider, server harness, HTTP/SSE helpers, `oc-bench`, mission-runtime fixtures |

Wave D (P2) shipped workspace-manifest integration (`escape-config`, `escape-runtime`
PDP, `escape-jobs` budget preflight, `escape-server` `/api/workspace`), Safe deploy
(`escape-types`/`escape-store` migration `0021` + `deploy_run`, `escape-jobs` `JobKind::Deploy`,
`escape-runtime/src/job/deploy/**`, `escape-server` `/api/job/deploy`, CLI wiring),
Session Audit (`escape-store/src/audit*`, `escape-runtime/src/audit/**`, `escape-server`
`/api/session/{sid}/audit`, UI `src/session/audit/**`) and the
fault-injection/replay suite (`escape-server/tests/fault_injection/**`,
`escape-testkit/fixtures/mission-runtime/`). Model policy (no automatic fallback;
same-model multi-key rotation only) is unchanged.

## Agents and model policy

Builtin agents (canonical ids, in canonical order): `engineer` (primary, the
DEFAULT — implements changes across crates, one owner per crate per wave),
`architect` (primary — docs-first design, writes design notes under `docs/`, no
code edits), `review` (primary — read-only diff review plus running the build
gates), `general` (subagent, the DEFAULT subagent, full tools), `explore`
(subagent — read-only search/navigation), `ui` (subagent — owns `ui/**` and
`web/**`), `docs` (subagent — owns `docs/**`, `README.md`, `AGENTS.md`),
`organizer` (subagent — persistent on-demand `role: "coordinator"` resource manager placed
as a peer of the calling session (`parent_id = caller.parent_id`, `depth = caller.depth`,
`metadata.peerID = caller`, so at root it sits at `depth = 0` alongside root with no
`parentID`) that inspects `key_health(include_models=true)`, spawns worker subagents
directly onto that main session (`parent_id = peerID`, `metadata.coordinatorID = organizer.id`)
while mediating completions/retries/`roster` and reporting back to `peerID`, assigns
healthy keys and verified models, awaits batches cleanly via `roster(wait_all=true)`, and
delegates builds/tests without holding direct `shell`/edit tools), `foreman` (subagent — persistent `role: "coordinator"` LLM conveyor manager that supervises the `job` belt: inspects queue depth, holds/releases, merges duplicate jobs, splits complex/failing pipelines, schedules timers/deps, executes serialized CI gates via `job`/shell, coordinates safe self-restarts, and never edits source files), `heavy` (subagent — whole-file reader with 120 step budget and untruncated `read` default, gated by `flags.heavy.enabled`), plus the hidden system agents `compaction`, `title`, `summary`.

Execution flags (`SessionFlags` via `GET`/`PUT /api/session/{sid}/flags` and `/complex`, `/basic`, `/heavy` slash commands): `flags.complex.{enabled, level: 0..=4, maxDepth?}` controls graded tree depth (`maxDepth = level + 1`) and Level ≥ 2 Complex side-effect restriction at the primary root (only `write`/`edit`/`patch`/`symbol_edit` are denied with `complex_side_effect_denied`; core `read`/`glob`/`grep`/`code_intel`/`shell`/`job`/`lane` and orchestration/plan/verify/coordinate tools stay available). Opening or continuing `organizer` requires `flags.complex.enabled && level >= 4` (`oc_config::flags::ORGANIZER_MIN_COMPLEX_LEVEL = 4`); below it the spawn is denied `organizer_level_required`. `flags.heavy.{enabled, primary}` toggles `heavy` subagent spawning and promotes primary sessions to whole-file untruncated `read` mode when direct tools are active (`Basic` or `Complex Level 1`, and hinting `organizer` to dispatch `heavy` workers under Complex Level ≥ 2).

Legacy ids and tool aliases are normalized at config load and permission evaluation: agent aliases (`build` → `engineer`, `plan` → `architect`, `reviewer` → `review`, `builder` → `foreman`) and tool action aliases (`code_map` → `code_intel`). Custom project agent templates (for example `.opencode/agent/*.md`) always remain optional non-builtin extensions.

- **Reliability & Orchestration Contracts (`docs/04`, `05`, `08`, `13`, `17`, `33`)**:
  - **Single completion delivery**: When a `Coordinator` (`organizer`) replies via `talk(kind="answer")` during a `subagent` spawn/continue cycle, the watcher marks completion cleanly without waking the parent a second time with `<subagent state="completed">`.
  - **Tree-busy UI & ACP safety**: Asynchronous delegation (`organizer` / workers) never blocks ACP turns (`serialize_prompts = 1`), while the UI and tree endpoints surface `treeWorking` (root OR any peer/child/retry busy), full-tree `interrupt`, and live retry countdown controls (`SessionStatus::Retry` / `session.retry.scheduled`).
  - **Goal ↔ `escape-jobs` verification gate & reopen**: `goal_complete` and `escape-observer` inspect tree-wide code mutations vs linked verification `job` outcomes before accepting `done`; user follow-ups on a session whose prior goal is terminal/blocked automatically reopen a runnable active goal epoch (preserving `409` on explicit `PATCH /api/experimental/goal/:id` reactivation).
  - **Recoverable retries & restart auto-resume**: Exhausted in-step transient provider/transport failures (`503`/`429`/transport) schedule durable delayed `escape-jobs` `JobKind::Prompt` auto-retries (`runtime:auto_retry`, delivery key `retry:{session}:{attempt}:{assistant_msg}`, persisted Scheduled/Cancelled snapshots, same model only, explicit Retry-After honored, no fallback) emitting `SessionStatus::Retry` + `session.retry.scheduled`; non-user-stopped interrupted active goals/missions auto-resume with bounded crash-loop protection after boot recovery.
  - **Mission runtime (P0+P1+P2 shipped)**: durable mission ledger `0020_mission_ledger` (mission/plan/checkpoint/mutation/verification/policy/wait projections, `mis_` epochs, idempotent recovery resume), capability broker/PDP (`capability_not_in_profile`, primary core exemptions, `subagent` `capabilities`), async verification recipes (`verify:<recipe>` jobs, nudge suppression), mission-aware step extension + compacted `<mission-state>` + durable same-model retry; P2 (Wave D `ea74265`, `d81fa37`, `99d5257`, `94a1b95`, `5f7360a`, `2a36eec`) adds strict `.escape-agent/workspace.json` manifest (`workspace_manifest.rs`, `GET /api/workspace`), `live_path_protected` PDP protection for manifest live/protected/`*.db`/`*.db-wal`/`*.db-shm` paths (read-only core allowed, deploy-only writes, job-deploy alternative; invalid manifests fail closed for mutations with `workspace_manifest_invalid`), budget preflight (`ResourceProbe`/`BudgetExceeded`), Safe deploy `JobKind::Deploy` + `deploy_run` migration `0021_deploy_audit` (`POST /api/job/deploy`, `GET /api/job/deploy{,/{id}}`, `job` action `deploy`, `deploy.phase` ledger-only event + ephemeral `job.deploy.phase`, interactive `SessionDeployPill` Safe Deploy stepper popover, staged atomic swap/rollback/boot recovery, DB/WAL/SHM untouched), Session Audit `GET /api/session/{sid}/audit` + UI dialog, and offline fault-injection/replay suite with constructed anonymized fixture. Residual: generated `../opencode` wire types/openapi not modified in Wave D/v0.15.0. Docs: `docs/34-mission-runtime.md`, `docs/17-interfaces.md`.
  - **Harness orchestration rules (updated)**: root may open multiple `organizer` peers (at Complex L4, default is one fresh `organizer` per distinct class/phase with `tree` context-box handoff, continuing via `sessionID` only within the same class); `organizer` is Level-4-gated (`organizer_level_required`) and cannot nest (`organizer_nesting_denied`); `foreman` is **multi-instance** (singleton cap removed), gated by `flags.foreman.enabled` (auto: off in Basic/L0, on in L1–L4; `foreman_disabled`), and cannot nest (`foreman_nesting_denied`), while `escape-jobs` lane semaphores serialize shared-target builds and `restart`/`deploy`; `SessionFlags.rootTools` supports 3-way `full` / `readonly` / `orchestrator` (auto: `full` at Basic/L1, `readonly` at L2–L3, `orchestrator` at L4; `complex_side_effect_denied` for mutations, `complex_orchestrator_tool_denied` for direct read/search/shell/lane/job-mutate in `orchestrator`); sibling subagent↔subagent talk is default-deny unless granted via spawn `allow_peers` (`subagent.allowPeers` metadata, `peer_messaging_denied`); workers cannot address foreman directly (`foreman_direct_denied`); organizer↔foreman talk/session_write require `topic` (`conveyor_topic_required`); `key_health(include_models=true)` exposes `agentSelections` and roster organizer/foreman credential labels. See `docs/05-subagents.md` / `docs/17-interfaces.md`.

Model policy: `models.chain` / `models.chains.<agent>` and `models.fallback` are kept in configuration and `PUT /api/config/models` for compatibility with the Models control-plane UI, while **automatic model fallback is disabled**: turns and compaction execute only their resolved model (same-model multi-key rotation via `KeyPool` stays active, including balanced healthy-key selection for subagents), and subagent spawns never advance across `models.chain` or silently override an explicit `model:` argument (`organizer` is a dedicated coordinator role whose configured model selection resolves `agent.organizer.model` -> `subagents.agents.organizer.model` -> `models.chains.organizer[0]` -> `subagents.default_model` -> parent model without fallback hops). Chat-picker visibility is `!models.hidden[ref] && providerConnected`; the chain and `models.favorites` only reorder picker rows. `PUT /api/config/models` applies to the next spawn/turn without a restart; only an external edit of the config file needs one.

## Build gates (run from `escape-agent/`)

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

During parallel work, scope to your crate:

```sh
cargo fmt -p <crate>
cargo clippy -p <crate> --all-targets -- -D warnings
cargo test -p <crate>
```

Never run workspace-wide commands while another agent is mid-write; wait for
the wave to finish or ask the coordinator.

## Release

Pushing a `vX.Y.Z` tag publishes a GitHub Release automatically; there is no
manual asset upload. The tag must equal `[workspace.package] version` in
`Cargo.toml` (minus the leading `v`), so bump the workspace version, refresh
`Cargo.lock` (`cargo metadata --format-version 1 > /dev/null`), and commit both
before tagging. `.github/workflows/release.yml` runs fmt/clippy/test, builds the
UI plus the `escape-cli` binary, and ships them as one archive with `web/dist` next
to the binary (exe-relative discovery). `workflow_dispatch` re-publishes an
existing tag. See `docs/23-release.md`.

## Test policy

- Tests are offline and deterministic: temp dirs, temp SQLite, fake HTTP/LSP/MCP
  servers, no API keys.
- Test behavior and wire shapes, not source text or getters.
- A bug fix gets a regression test that fails before and passes after.
- Scenario tests go through HTTP (`escape-server/tests/http.rs`), not internal
  functions, once the route exists.

## Coordination

- One owner per crate per wave; never edit another owner's crate.
- Public API changes are announced in `docs/17-interfaces.md` and in the
  handoff. Downstream crates must not be broken silently.
- Shared file edits (workspace `Cargo.toml`, `escape-server/src/lib.rs`) belong to
  the integration owner only.
- Use the cargo lane protocol (`.opencode/skill/rust-build-test/SKILL.md` or
  the `job` conveyor `cargo:*` lane) when several agents share a target
  directory.
