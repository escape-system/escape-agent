# 34 — Mission Runtime

Status: **P0 (§4.1–§4.5) is implemented and shipped (Wave B, commits
`4501e7b`..`fa9d04a`); P1 (§5) is implemented and shipped (Wave C, commits
`bf21f8a`, `00e41f3`, `423510c`, `0ecaf34`, `f79e716`, `9970e89`, `4821bab`,
plus harness rules `1a20e88`); P2 (§6) is implemented and shipped (Wave D,
commits `ea74265` foundation/types/store/migration 0021/workspace manifest,
`d81fa37` Session Audit UI panel, `99d5257` manifest integration/PDP/budget
preflight, `94a1b95` Safe deploy `JobKind::Deploy`, `5f7360a` Session Audit API,
`2a36eec` fault-injection/replay suite).** "Current behavior (defect)"
paragraphs preserve the pre-P0 historical baseline and name the old code paths;
each phase section's "Shipped (Wave ...)" paragraph and the source are normative
for landed behavior. `docs/17-interfaces.md` and the source win when prose
disagrees. Wave D did not change the sibling generated wire types/openapi
(`../opencode` is not present in this checkout); P2 wire shapes are exported
from `escape-types` and documented below.

The Mission Runtime turns a long-running session tree into a continuous,
durable, observable **mission**: one event-sourced ledger is the single source
of truth for mutations, verification, waits, plan state and policy decisions;
blocking foreground work can always be detached; verification evidence is
scoped to a repo root and a code snapshot; liveness is progress-aware and
repair is non-destructive first; primary capabilities cannot be stripped away;
and a workspace manifest drives safe deployment and self-diagnostics.

## Contents

1. [Problem and evidence](#1-problem-and-evidence)
2. [Goals, non-goals, invariants](#2-goals-non-goals-invariants)
3. [Architecture](#3-architecture)
4. [P0 — Correctness and orchestration foundations](#4-p0--correctness-and-orchestration-foundations)
   - 4.1 [Sandbox secret guard is path/token-aware](#41-sandbox-secret-guard-is-pathtoken-aware)
   - 4.2 [Wait Manager and real background detach](#42-wait-manager-and-real-background-detach)
   - 4.3 [Verification ledger, classification and scoping](#43-verification-ledger-classification-and-scoping)
   - 4.4 [Progress-aware liveness and non-destructive repair](#44-progress-aware-liveness-and-non-destructive-repair)
   - 4.5 [Capability preservation and structured denials](#45-capability-preservation-and-structured-denials)
5. [P1 — Durable ledger, broker, async verification, continuity](#5-p1--durable-ledger-broker-async-verification-continuity)
   - 5.1 [Mission/Work Ledger](#51-missionwork-ledger)
   - 5.2 [Capability Broker and single PDP](#52-capability-broker-and-single-pdp)
   - 5.3 [Async verification pipeline and recipes](#53-async-verification-pipeline-and-recipes)
   - 5.4 [Context, step and provider continuity](#54-context-step-and-provider-continuity)
6. [P2 — Manifest, Safe deploy, Session Audit, fault suite](#6-p2--manifest-safe-deploy-session-audit-fault-suite)
   - 6.1 [Workspace manifest](#61-workspace-manifest)
   - 6.2 [Safe deploy JobKind](#62-safe-deploy-jobkind)
   - 6.3 [Session Audit and self-diagnostics](#63-session-audit-and-self-diagnostics)
   - 6.4 [Fault-injection and replay tests](#64-fault-injection-and-replay-tests)
7. [Data model and migrations](#7-data-model-and-migrations)
8. [Wire, HTTP and SSE contracts](#8-wire-http-and-sse-contracts)
9. [State machines](#9-state-machines)
10. [Compatibility and migration](#10-compatibility-and-migration)
11. [Rollout order](#11-rollout-order)
12. [Risks and mitigations](#12-risks-and-mitigations)
13. [Test plan and acceptance matrix](#13-test-plan-and-acceptance-matrix)
14. [Performance](#14-performance)
15. [Documentation updates](#15-documentation-updates)

## 1. Problem and evidence

### 1.1 Reported session incident

The "Root cause in current code" column records the pre-Wave-B baseline
(historical); P0 rewrote or removed most of those paths. Shipped fixes are in
§4.1–§4.5.

A single mission ran as a 52-session tree for roughly 16 hours, consumed about
1.37 M input tokens, and still ended fragmented. The observable failures:

| Symptom | What happened | Root cause in current code |
|---|---|---|
| Blocked artifact | A search/product glob (`opencode*`, `escape*`) was rejected by the secret guard as if it named a protected credential artifact. | `wildcard_token_marker` in `crates/escape-tools/src/sandbox/protection.rs:58-103` matches wildcard tokens by first-5-char prefix and substring, with no path or token position context. |
| 25 permission denials | Denials returned a single flat message with no machine-readable reason or alternative path, so the agent retried variations instead of delegating. | `authorize` in `crates/escape-runtime/src/turn/permissions/authorize.rs:164-221` maps deny to one `StructuredError` string; no `reasonCode`, no alternative, no `policy.denied` event. |
| No-op background | Pressing background during a running build returned `204`, but the turn kept blocking until timeout; the button appeared to work. | `POST /api/session/{sid}/background` (`crates/escape-server/src/data/session/run.rs:38-58`) calls `Runtime::request_background`, which sets `ActorHandle.background: AtomicBool` (`crates/escape-runtime/src/runtime/actor.rs:12-35`). Shell foreground wait (`ShellJobTool::await_job`, `crates/escape-runtime/src/job/shell_tool.rs:193-237`) never reads that flag; only the subagent wait does (`crates/escape-runtime/src/subagent/wait/child.rs:214-218`). |
| Verify nudge loop | `verify_on_stop` kept nudging about a repo the turn never touched, or nudged after wrapped verification (`flock`, `bash -lc`, `xargs`, scripts) that the classifier could not see. | Verification recognition (`turn/verify/shell_verify.rs:9-107`, `shell_parse.rs:9-64`) has no `flock`, `xargs`, script or arbitrary wrapper support; evidence is volatile `TurnStats` (`turn/stats.rs:8-28`) and tree-root-only in-memory `SupportReliabilityState` (`runtime/reliability/state.rs:5-17`). |
| Cancelled builds | The observer cancelled a progressing `cargo build`/`cargo test` because liveness only tracked turn-level activity. | `last_activity_ms` updates only on observe start/settle, host flags and model admission (`crates/escape-observer/src/engine/run.rs:27-90,256`); streaming deltas, tool stdout and job log writes are invisible. `FlightStrip` (`crates/escape-observer/src/registry/strip.rs:193-196`) is strictly elapsed-since-start. |
| Fragmented state | Goal, plan, mutations, verification, waits and policy denials lived in five places (transcript, `TurnStats`, in-memory reliability state, `job` rows, `session.metadata`). A restart or compaction lost the thread. | No mission ledger exists. `Retry`/`goal` continuations are point fixes (`runtime/reliability/goal.rs:108-236`) and compaction re-summarizes prose. |
| Capability loss | Complex Level ≥ 2 stripped `read`, `glob`, `grep`, `code_intel`, `shell`, `job`, `lane` from the primary root. | `session/instructions.rs:7-27` restricted list; stripping repeated in `session/refresh.rs:208-222`, `compaction/inbox.rs:312-331`, `pressure.rs:52-76`, `turn/tools/run/execution.rs:47-66`, ACP hook (`escape-server/src/data/antigravity_acp/turn_hook/hook.rs:118-124`) and MCP bridge (`turn/mcp_bridge.rs:111,236`). |

### 1.2 Verified current-code facts (pre-Wave-B baseline for the design)

- **Wave B update**: migration head is `0019_verification_ledger`
  (`verification_record`, `verify_nudge`, `mission_checkpoint`, `mutation_record`);
  P0 adds WaitManager, durable verification/mutation/checkpoint events,
  progress-aware observer repair and structured `PolicyDenial`. Remaining bullets
  in this section describe the original baseline.
- **Workspace**: `/root/escape-agent` is the Cargo workspace root, 18 members
  (`escape-types`, `escape-alloc`, `escape-store`, `escape-config`, `escape-llm`, `escape-runtime`,
  `escape-tools`, `escape-observer`, `escape-subagents`, `escape-jobs`, `escape-mcp`, `escape-lsp`,
  `escape-plugin`, `escape-antigravity`, `escape-pty`, `escape-server`, `escape-testkit`, `escape-cli`).
- **Store**: migrations run through `escape-store/src/schema/mod.rs:28-119`; current
  head is `0018_goal_wait_until`; `0001_wire` checksum is frozen; new migrations
  append (`0019+`). `event` log (`escape-store/src/event/mod.rs:63-207`) has dense
  per-aggregate `seq`, persists+projects in one transaction, and `Runtime::emit`
  (`escape-runtime/src/runtime/events.rs:10-48`) publishes durable events only after
  commit.
- **Jobs**: `job` table stores durable snapshots (`docs/33`), `JobKind` is
  `command|prompt|restart`, `JobState` has `scheduled|waiting_dep|held|queued|
  running|pending_restart|succeeded|failed|cancelled|merged`. Completion
  notifications use durable inbox rows with deterministic id
  `msg_job_{job}_{sid}` (`oc-cli/src/job/delivery.rs:31-76`), duplicate ->
  `Conflict` ignored, so delivery is idempotent.
- **Tool parts**: `ToolState::Running{input, metadata}`,
  `Completed{input,output,metadata}` and `Error{error,metadata}` exist in
  `escape-types/src/message/assistant.rs:30-59`. `report_tool_progress`
  (`turn/tools/mod.rs:41-52`) -> `apply_tool_progress`
  (`turn/tools/outcome.rs:38-69`) durably persists metadata and publishes
  ephemeral `session.tool.progress`; today only subagent spawn/continue/partition
  report progress.
- **Observer**: `RepairKind` (`crates/escape-observer/src/verdict/mod.rs:72-106`) includes
  `retry_tool`, `cancel_tool`, `restart_subagent`, `compact_context`,
  `switch_model`, `repost`, `request_budget_extension`; runtime `retry_tool`
  returns "not wired into runtime yet" (`crates/escape-runtime/src/observer/repair.rs:203-205`).
  Repair budget is 5/10 min, 2/target (`observer/engine/repair.rs:128-187`).
  `is_strip_overdue` (`observer/engine/wake.rs:17-32`) exempts a strip while a
  direct child is busy; it does not know about tool/job progress.
- **verify_on_stop**: nudge path in `turn/run/after.rs:143-195`, `verify_nudges
  < 2`, radar scoped to `turn.directory` (`escape-tools/src/code_map/radar/mod.rs:104-175`,
  unbounded root). No durable verification table exists.
- **Provider retry**: `turn/stream/retry.rs` classifies 401/403 Auth, 402 Quota,
  429 RateLimit, 408/425/5xx Transport; same resolved model only, no fallback;
  `KeyPool` cooldowns are in-memory; durable retry (`runtime/reliability/retry.rs:13-14,183-264`)
  schedules `JobKind::Prompt` `runtime:auto_retry` with attempts tracked
  in-memory only.
- **Compaction**: one run emits exactly one
  `session.compaction.started -> ended|failed` pair with authoritative `trigger`;
  `temporary` boxes expire, `stable` boxes survive (`docs/25`).
- **Invariants** already enforced and preserved by this design: optional JSON
  fields omitted never `null`; epoch-ms timestamps; prefixed opaque ids; no model
  fallback; `unsafe_code` forbidden; no stubs/`todo!()`/fake success; durable
  boundaries survive kill -9; terminal events publish after commit; peer messages
  materialized at enqueue; goal/observer verification gate; performance budgets
  in `docs/15` are release gates.

## 2. Goals, non-goals, invariants

### 2.1 Goals

1. **One source of truth.** A durable, append-only Mission/Work Ledger records
   missions, plan nodes, checkpoints, mutations, verifications, policy denials,
   waits and deploy phases; derived state (unverified files, blocker caps, audit
   totals) is computed from it and rebuildable.
2. **Blocking work is always detachable.** Foreground shell jobs and subagent
   waits register with a per-session Wait Manager; a background request atomically
   detaches every detachable foreground wait and returns a tool result promptly,
   with the job/child continuing and notifying through the durable inbox.
3. **Verification is honest.** Wrapped/scripted/pipelined verification commands
   are recognized; evidence is scoped to `(repo root, snapshot hash, coverage)`;
   unrelated repos never trigger nudges; unchanged code never nudges; failed
   verification caps at 2 nudges per blocker.
4. **Liveness is progress-aware; repair is non-destructive first.** Streaming
   output, tool stdout, job log writes and child activity count as progress.
   Observer repair escalates `notify -> steer -> requeue -> checkpoint ->
   (cancel|restart|interrupt|compact)` and never kills a coordinator with active
   children; a durable checkpoint is committed before any destructive action.
5. **Primary capabilities are never removed.** Complex level, role and flags may
   restrict side-effect tool families (`write/edit/patch/symbol_edit`) at the
   root, never core read/plan/verify/coordinate capabilities. Every denial carries
   a structured `reasonCode` and an `alternative`.
6. **Missions survive restarts and compaction.** Checkpoints and typed mission
   state survive kill -9; inbox rows are not lost; side effects are idempotent;
   compaction preserves the typed mission block and exactly one started->ended
   pair; provider 429/503 retries are durable and same-model.
7. **Deployment is safe and auditable.** A `JobKind::Deploy` stages, validates,
   atomically swaps, health-gates and rolls back; ordinary tools cannot write
   live paths; Session Audit explains what happened as structured JSON + UI.

### 2.2 Non-goals

- Automatic model fallback remains disabled. The chain/favorites only order
  the chat picker; a failed model fails or retries on the same model.
- No new UI framework, no new server dependency, no schema edits to
  `0001_wire`, no removal/rename of existing routes/events/fields.
- No cross-host distributed ledger; one SQLite database (WAL) remains the
  durable store.
- The Mission Runtime does not replace `escape-jobs`, `escape-observer`, `escape-subagents`
  or `goal`; it references their durable rows and adds a ledger + new seams.

### 2.3 Invariants (must hold in every phase)

- Optional JSON fields are omitted, never `null`; timestamps are epoch-ms `i64`;
  all ids are prefixed opaque strings (`mis_`, `wait_`, `chk_`, `ver_`, `pln_`
  plus existing `evt_`, `ses_`, `msg_`, `job_`, `per_`).
- Wire compatibility source of truth remains
  `../opencode/packages/client/src/promise/generated/types.ts` and
  `../opencode/packages/protocol/openapi.json`; changes there are deliberate
  and additive.
- Durable events commit before publish; terminal events publish only after
  commit; projections update in the same SQLite transaction.
- `unsafe_code` is forbidden workspace-wide; no stubs, `todo!()`, fake success
  or placeholder behavior.
- Tests are offline and deterministic (temp dirs/SQLite, fake provider/HTTP/LSP/
  MCP/SSE, no API keys); a bug fix gets a fail-before/pass-after regression test;
  HTTP scenarios go through `escape-server/tests/http.rs` once a route exists.
- Performance budgets in `docs/15` remain release gates: durable commit
  ≤ 2 ms p95 / ≤ 10 ms p99, SSE per subscriber ≤ 64 KB, idle RSS ≤ 60/80 MB,
  SSE fanout CPU ≤ 1 ms p95 at 100 subscribers.

## 3. Architecture

### 3.1 Layers and seams

```
┌────────────────────────────────────────────────────────────────────────────┐
│ UI (ui/vendor/opencode/packages/app)                                       │
│  waits fold (GET /waits + session.wait.updated) · audit panel · deploy     │
└───────────────────────────────────▲────────────────────────────────────────┘
                                    │ HTTP / SSE (additive)
┌───────────────────────────────────┴────────────────────────────────────────┐
│ escape-server                                                                   │
│  session routes (+ /waits) · mission routes · workspace · audit · deploy    │
│  SSE bus, durable event stream (/api/event)                                 │
└───────────────────────────────────▲────────────────────────────────────────┘
                                    │
┌───────────────────────────────────┴────────────────────────────────────────┐
│ escape-runtime                                                                  │
│  WaitManager · Capability/PDP · Verification recorder · Liveness heartbeats │
│  Observer repair ladder · Mission/Checkpoint coordinator · Turn hooks       │
│  escape-jobs JobService (Command/Prompt/Restart + Deploy)                       │
└──────────┬───────────────────────────────┬─────────────────────────────────┘
           │                               │
┌──────────▼───────────────┐    ┌──────────▼─────────────────────────────────┐
│ escape-store (SQLite WAL)    │    │ escape-config / escape-tools                       │
│  0019 verification ledger│    │  workspace manifest (.escape-agent/        │
│  0020 mission ledger     │    │  workspace.json) · path-aware secret guard │
│  0021 deploy + audit     │    │  shell parser / wrapper stripping          │
└──────────────────────────┘    └────────────────────────────────────────────┘
```

### 3.2 Component responsibilities

| Component | Crate | Responsibility | New/changed |
|---|---|---|---|
| Wait Manager | `escape-runtime` (`crates/escape-runtime/src/runtime/waits.rs`) | Per-session `WaitManager` registry of foreground/detached waits; `WaitHandle`, `Runtime::waits_snapshot`, atomic first-wins transitions, detach channels; shell/job and subagent hooks; ephemeral `session.wait.updated`. | Shipped (P0-2) |
| Secret guard | `escape-tools` | Path/token-aware protected-artifact detection, operand positions only (`crates/escape-tools/src/sandbox/{protection.rs,guard.rs,operands/}`). | Rewritten (P0-1, shipped) |
| Shell classifier | `escape-tools` + `escape-runtime` | Shared wrapper stripping + verification classification + repo root inference + snapshot hash. | Shipped (P0-3) |
| Verification ledger | `escape-store` + `escape-runtime` | Migration `0019`: `verification_record`, `verify_nudge`, `mission_checkpoint`, `mutation_record`; event-sourced projections; derived unverified state. | Shipped (P0-3) |
| Liveness/repair | `escape-runtime` + `escape-observer` | Throttled progress heartbeats; `FlightStrip.last_progress_ms`; non-destructive `RepairKind` ladder; checkpoint-before-destructive. | Shipped (P0-4) |
| Capability/PDP | `escape-tools` (parse) + `escape-runtime` (decision) | Structured `PolicyDenial` (`metadata.policy`, durable `policy.denied`), core capability preservation, mission capability profile, single PDP, computed tool lists, delegation. | P0-5 + P1 broker shipped (`escape-runtime/src/capability/**`, `escape-tools/src/capability*`) |
| Mission Ledger | `escape-store` + `escape-runtime` | Migration `0020`: mission, event, plan node, delivery; 0019 checkpoint/mutation/verification reused; event-sourced projections; checkpoints; kill -9 recovery/resume. | Shipped (P1; `escape-store/src/mission/**`, `escape-runtime/src/mission/**`, `recover/**`) |
| Async verification | `escape-runtime` + `escape-jobs` + `escape-config` | `.escape-agent/workspace.json` recipe loader, recipe scheduling/coalescing, job watch/metadata, ledger statuses, nudge suppression, boot reattach. | Shipped (P1; `turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`) |
| Continuity | `escape-runtime` | Mission-aware step extension, typed compaction state block, durable same-model retry with persisted attempts. | Shipped (P1; `turn/budget/mission.rs`, `turn/compaction/mission_state.rs`, `reliability/retry.rs`) |
| Workspace manifest | `escape-config` + `escape-runtime` + `escape-jobs` + `escape-server` | `.escape-agent/workspace.json` parse/validate/discover; repos, recipes, protected/live paths, services, budgets; PDP live/protected path policy; budget preflight; `GET /api/workspace`. | Shipped (P2; `escape-config/src/{workspace,workspace_manifest}.rs`, `escape-runtime/src/capability/manifest.rs`, `escape-jobs/src/budget.rs`, `escape-server/src/data/workspace.rs`) |
| Safe deploy | `escape-jobs` + `escape-runtime` + `escape-store` + `escape-server` | `JobKind::Deploy` phases, `deploy_run`, atomic swap, health gate, rollback, kill -9 recovery; `POST /api/job/deploy`; `job` deploy action. | Shipped (P2; `escape-runtime/src/job/deploy/**`, `escape-store/src/deploy.rs`, `escape-server/src/data/job_deploy.rs`) |
| Session Audit | `escape-store` + `escape-runtime` + `escape-server` + UI | On-demand bounded report from indexed durable tables; thresholds; `GET /api/session/{sid}/audit`; UI panel. | Shipped (P2; `escape-store/src/audit*`, `escape-runtime/src/audit/**`, `escape-server/src/data/session/audit.rs`, UI `src/session/audit/**`) |
| Fault suite | `escape-server` tests + `escape-testkit` | Offline fault-injection + anonymized incident replay fixtures. | Shipped (P2; `escape-server/tests/fault_injection/**`, `escape-testkit/fixtures/mission-runtime/`) |

### 3.3 Data flow (one mission step)

```
prompt -> inbox (durable, materialized)
   -> turn starts -> capability/PDP authorizes each tool:
        Deny -> ToolState::Error{metadata.policy} + durable policy.denied + ledger policy_denied
   -> mutation tool succeeds -> mutation.recorded event + snapshot_hash recomputed for repo_root
   -> verification command / recipe:
        job (Command, metadata.verification) -> verification.queued/started/recorded
        -> derived unverified recomputed (coverage at snapshot_hash)
   -> foreground wait registers in WaitManager (tool part Running metadata waitID)
        -> detach request -> wait foreground->detached, tool part Completed
           metadata {background:true, ...}, job continues, completes via durable inbox
   -> progress heartbeat -> observer FlightStrip.last_progress_ms
        -> overdue? -> Notify -> Steer -> Requeue -> Checkpoint -> Cancel (ladder)
   -> turn settles -> mission checkpoint (trigger turn.settle) + ledger event
```

### 3.4 Ledger as source of truth; projections rebuildable

The ledger is append-only (`mission_event` has dense `seq` per mission,
`UNIQUE(mission_id, seq)`). Projection tables (`mission`, `mission_plan_node`,
`mutation_record`, `policy_denied`, `verification_record`) are updated in the
same SQLite transaction as the event. Their state can be deterministically
recomputed from `mission_event`; a rebuild path may drop and replay projection
rows. Derived views (unverified files, nudge counts, audit aggregates) are
queries over the ledger, never in-memory counters that reset on boot.

### 3.5 Ownership (implementation waves)

| Area | Owning crate(s) | Expected files |
|---|---|---|
| Wire types, ids, payloads | `escape-types` | `src/id.rs`, `src/payload/*`, `src/message/*` |
| Migrations, repos | `escape-store` | `src/schema/mod.rs`, `src/schema/extensions.rs` (0019/0020/0021 shipped), `src/verification.rs`, `src/mission/**`, `src/deploy.rs`, `src/audit.rs` + `src/audit/{verify,jobs,usage}.rs`, `src/event/project_mission.rs` |
| Manifest, permissions context | `escape-config` | `src/workspace.rs` (recipe loader + shared validation), `src/workspace_manifest.rs` (full P2 manifest), `src/permissions.rs`, `src/agents/*` |
| Sandbox/parser/PDP parse/code_intel | `escape-tools` | `src/sandbox/*`, `src/shell_parse.rs`, `src/code_map/radar/*`, `src/capability*` (shipped P1) |
| WaitManager, verification, liveness, repair, ledger coordinator | `escape-runtime` | `src/runtime/{waits,liveness,checkpoint}.rs`, `src/turn/verify/*`, `src/observer/*`, `src/mission/**`, `src/capability/**`, `src/recover/**` |
| Observer strip/liveness/verdict | `escape-observer` | `src/registry/strip.rs`, `src/verdict/mod.rs`, `src/engine/*` |
| Jobs/deploy | `escape-jobs`, `escape-runtime/src/job` | `src/service/*`, `src/budget.rs`, `src/job/deploy/**` |
| Routes, SSE, audit | `escape-server` | `src/data/session/*`, `src/data/mission.rs`, `src/data/workspace.rs`, `src/data/job_deploy.rs`, `src/data/session/audit.rs`, `src/observer_host/*` |
| UI | `ui/vendor/opencode/packages/app` | `src/session/requests/*`, `src/session/audit/*`, `composer/*`, `session/agent-panels/*` |

## 4. P0 — Correctness and orchestration foundations

P0 is five independent fixes that remove the incident's direct causes. They
shipped across Wave B commits `4501e7b`..`fa9d04a` (P0-1/P0-4a, line-budget
refactor `f0aa26c`, P0-4b/P0-3/P0-5/P0-2), each with its own acceptance tests.

### 4.1 Sandbox secret guard is path/token-aware (P0-1 — shipped)

**Pre-P0 behavior (historical defect, fixed in Wave B).** `crates/escape-tools/src/sandbox/protection.rs` had
protected markers for provider credential JSON files, two SQLite database
filenames, and protected directory patterns (`.ssh/id_*`, `.aws/credentials`,
`.aws/config`, `.netrc`); `matched_protected_marker` (107-127) normalizes
case and slashes and tests substring anywhere in the string;
`wildcard_token_marker` (58-103) splits on whitespace and `;|&=,`, takes any
token containing `*`/`?`, and declares a match when the glob matches and either
`?` is present, the basename starts with the artifact's first 5 chars, or the
artifact starts with a literal. This blocks workspace globs like `opencode*`,
`escape*`, `**/opencode*`, and regex-escaped `escape\.db` anywhere in a command or
prompt; it also falsely matches `.ssh/id_*`-style fragments anywhere if some
other token has a wildcard. `pre_tool_use_secret_guard` (`guard.rs:9-98`) scans
raw strings of many fields including prompts, patterns and patch bodies.

**Shipped behavior (Wave B, P0-1 — `d1ed7a1`; operands split by `f0aa26c`).**
Implemented in `crates/escape-tools/src/sandbox/{protection.rs,guard.rs,operands/{mod,lexer,scan,search,network}.rs}`:

- `pre_tool_use_secret_guard_denial(tool, input) -> Result<(), oc_types::PolicyDenial>`
  (re-exported from `oc_tools::sandbox`) returns structured
  `reasonCode: "protected_artifact"`, `source: "sandbox"`,
  `alternative: {kind:"none", description:"Protected credential artifacts cannot be
  accessed by tools."}`; `pre_tool_use_secret_guard(tool, input) -> Result<(), String>`
  is preserved as a compatibility wrapper returning the denial message.
- `is_protected_secret_path(path: &Path) -> bool` keeps its existing signature for
  explicit path fields (exact lexical + canonical/symlink check); marker lookup is
  internal (`exact_path_marker`) and `matched_protected_marker(text)` accepts one
  path/glob operand through `protected_path_operand`/`protected_glob_operand`
  helpers, never whole-command/prose substring scanning.
- The shell operand scanner strips heredocs, quotes and escapes, recurses into
  wrappers (`env`/`nice`/`timeout`/`flock`/`xargs`/`bash -c` etc.) and command
  substitution, skips known data/pattern options for `grep`/`find`/`sed`/`awk`/`git`/
  `curl`/`wget`/interpreters/`echo`/`printf`, and inspects redirection targets and
  glob tokens in file-operand positions. `skill_lint.path` is also inspected.
- Per-tool field policy from the table below is implemented. The allowed/blocked
  corpus lives in `crates/escape-tools/src/sandbox/{protection.rs,tests.rs}` and
  includes the observed `ls -la /usr/local/bin/opencode*` regression
  (`secret_guard_regression_allows_workspace_globs_patterns_and_prose`,
  fail-before/pass-after).

**Behavior (specified in Wave A; shipped in Wave B).**

- Replace raw substring scanning with **path/token-aware extraction**. The two
  helpers are operand-aware:
  - `is_protected_secret_path(path) -> bool` stays the exact lexical/canonical
    check for a single path operand (quote/escape stripping, `~` expansion,
    symlink resolution when the path exists). It is used for explicit path fields.
  - `matched_protected_marker(operand)` only inspects **one path-like operand in
    file-operand position**, never prose; the internal
    `protected_path_operand`/`protected_glob_operand` helpers enforce that.
    A glob matches only when it can denote a protected artifact under a protected
    directory/marker (for example `**/.aws/credentials`, `.ssh/id_*`), not by
    prefix similarity to a bare workspace glob.
- Per-tool field policy for `pre_tool_use_secret_guard(tool, input)`:

| Tool | Fields scanned | Fields explicitly NOT scanned as paths |
|---|---|---|
| `read`, `write`, `edit` | `path` | (none; these are file operands) |
| `symbol_edit` | target path (`path`/`file`, including `edits[]` entries) | `symbol`, content fields |
| `patch` | header target paths extracted from `patchText` (`*** Update File:`, `*** Add File:`, `*** Move to:`, diff `+++ b/...`) | hunk body prose |
| `glob` | `path` (root) and `pattern` only when it is a protected-dir glob | bare workspace patterns `opencode*`, `escape*`, `**/opencode*`, `crates/escape*` |
| `grep` | `path`, `include` | `pattern` (regex, even `escape\.db`) |
| `code_intel` | `path`, `files[]`, `paths[]` | `query`, `pattern`, `grep_in` |
| `shell`, `lane`, `job` | command parsed by the shared shell tokenizer/wrapper stripper; file operand positions (argv path arguments, redirection targets, glob tokens in operand positions), `workdir`, `cwd` | `echo` strings, heredoc bodies unless used as a file operand, prompt text in `job(action=prompt)` |
| `webfetch` | URL path component when it is path-like (e.g. `file://` or path segments) | query-only URLs are allowed |
| `websearch` | nothing (query is prose) | `query` |

- Quotes/escapes/`~`/symlinks are resolved for exact protected paths in path
  positions. `~/.ssh/id_*`, `"$HOME/.aws/credentials"`, `..//.ssh/id_ed25519` and symlink
  targets pointing at protected artifacts remain blocked; bare `ls escape*`,
  `find . -name 'opencode*'`, and `grep 'escape\.db'` are allowed.
- On block the guard returns the structured denial (P0-5):
  `PolicyDenial { reasonCode: "protected_artifact", action: "fs.read|fs.write|fs.search|process.exec", resource: <operand>, alternative: { kind: "none", description: "Protected credential artifacts cannot be accessed by tools." }, source: "sandbox" }`.

**Tests (P0-1 — shipped).** Unit corpus in `escape-tools` (`protection.rs` tests + sandbox
tests):
- Allowed: `opencode*`, `escape*`, `ls escape*`, `find . -name 'opencode*'`,
  `**/escape*`, `grep 'escape\.db'`, prompt text containing marker words, regex
  patterns containing the DB name, heredoc prose.
- Blocked: exact protected paths, `~/.ssh/id_*`, `**/.aws/credentials`,
  quoted/escaped forms, symlink to protected artifact, redirection target to a
  protected path.
- A fail-before/pass-after regression reproduces the observed `opencode*` false
  positive.

### 4.2 Wait Manager and real background detach (P0-2 — shipped)

**Pre-P0 behavior (historical defect, fixed in Wave B).** `ActorHandle.background: AtomicBool`
(`escape-runtime/src/runtime/actor.rs:12-35`) is reset before every inbox item
(`drain`, 236-262); `request_background` (`runtime/lifecycle.rs:65-86`) sets it
only when running; `take_background_request` is dead code;
`clear_background_request` is called from tool-step end and settle paths. Only
the subagent wait reads it (`crates/escape-runtime/src/subagent/wait/child.rs:214-218`). Foreground shell
`ShellJobTool::await_job` (`job/shell_tool.rs:193-237`) blocks on
`jobs.wait(job_id, timeout)` and on timeout unsubscribes (which cancels the job
when the session is the last party); it never detaches. The route
`POST /api/session/{sid}/background` always answers `204` and discards the
returned bool. UI `background.ts:33-185` scans assistant messages for running
tool parts to derive blocking and `model.ts:126-156` disables the button on
child/worker sessions.

**Shipped behavior (Wave B, P0-2 — `fa9d04a` runtime/server, `c97de50` UI).**

`crates/escape-runtime/src/runtime/waits.rs` implements the in-memory per-session
`WaitManager` (`WaitRecord`, per-wait `tokio::sync::watch` detach channel, terminal
removal, `WaitHandle` drop guard cancelling active waits with reason `"dropped"`).
Public/crate APIs: `Runtime::waits_snapshot(session_id) -> Vec<WaitInfo>` (public;
active `foreground`/`detached` waits in creation order), crate
`Runtime::register_wait`, `WaitHandle::{id, is_detached, detached, settle,
settle_if_foreground}`, and the
`Runtime::request_background(session_id) -> Result<bool, RuntimeError>` shim
(`crates/escape-runtime/src/runtime/lifecycle.rs`) delegating to the manager and
returning `true` iff at least one backgroundable foreground wait detached.
`ActorHandle.background`, `take_background_request`, `clear_background_request`
and `has_background_request` are removed. `GET /api/session/{sid}/waits` is
served by `crates/escape-server/src/data/session/waits.rs` (`200 {"waits":[...]}`,
`404`, `503`); `POST /api/session/{sid}/background` keeps its 204/404/503
idempotent contract. The UI fold/fetch lives in
`ui/vendor/opencode/packages/app/src/session/requests/waits.ts`
(`parseWaitInfo`, `foldWait`, `resyncWaits`, `fetchSessionWaits`,
`createSessionWaits`).

#### 4.2.1 Wait registry and types

A per-session `WaitManager` owns a registry `session_id -> Vec<WaitEntry>`.
`WaitInfo` (wire, camelCase):

```rust
pub struct WaitInfo {
    pub id: WaitId,                 // "wait_..."
    #[serde(rename = "sessionID")] pub session_id: String,
    #[serde(rename = "toolCallID")] pub tool_call_id: String,
    pub kind: WaitKind,             // "shell" | "subagent" | "other"
    #[serde(rename = "targetID")] pub target_id: String, // job_id or child session id
    #[serde(rename = "canBackground")] pub can_background: bool,
    pub status: WaitStatus,         // "foreground"|"detached"|"completed"|"failed"|"cancelled"|"timeout"
    pub created: i64,               // epoch ms
    #[serde(skip_serializing_if = "Option::is_none")] pub detached: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub settled: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")] pub reason: Option<String>,
}
```

Internally each entry owns a `tokio::sync::watch` detach channel and a
single-transition state (compare-and-set under a small per-session lock). There
is **no** global or actor-level boolean and **no** consume-once flag. Parallel
foreground waits in one turn each have their own wait id and channel; a detach
signal wakes all of them.

`ActorHandle.background`, `take_background_request`,
`clear_background_request`, `has_background_request` are removed. Keep
`Runtime::request_background(&self, session_id) -> Result<bool, RuntimeError>`
as a compatibility shim delegating to the WaitManager: `Ok(true)` when at least
one backgroundable foreground wait transitioned to `detached`; absent session,
idle session or no backgroundable wait returns `Ok(false)`.

#### 4.2.2 Registration and transitions

| Source | `kind` | `targetID` | initial `status` | `canBackground` |
|---|---|---|---|---|
| Foreground conveyor shell job (`ShellJobTool::await_job`) | `shell` | `job_...` | `foreground` | `true` |
| Explicit background shell (`background: true`) | `shell` | `job_...` | `detached` | `false` |
| Foreground subagent wait (`finish_foreground`) | `subagent` | child `ses_...` | `foreground` | `true` |
| Explicit background spawn/continue/partition | `subagent` | child `ses_...` | `detached` | `false` |
| Generic/other wait | `other` | tool-defined | `foreground` | `false` |

Transitions are **first-wins atomic**:

- `foreground -> detached | completed | failed | cancelled | timeout`
- `detached -> completed | failed | cancelled`
- terminal states are absorbing.

A completion that commits before a detach request wins; the later detach is a
no-op (`Ok(false)` if nothing else detached). A detach that wins makes timeout
and cancel inert for that wait: the job/child continues, and only its real
terminal state settles the wait (`completed|failed|cancelled`). `request_background`
detaches **all** foreground waits with `canBackground` for that session
idempotently; repeated calls return `Ok(false)`. For child/worker sessions the
POST acts on that session's own waits only (never the parent's).

#### 4.2.3 Foreground shell behavior

`ShellJobTool` enqueues the job with `notify_on_finish: true` and
`notify_session_id: session` for both foreground and background, so completion
delivery exists from the start. On queue it persists durable Running metadata via
`report_tool_progress`/`apply_tool_progress`:

```jsonc
// ToolState::Running.metadata
{ "waitID": "wait_...", "status": "running", "job": "job_...", "ticket": 12,
  "lane": "cargo:...", "subscribed": true }
```

Then it races `jobs.wait(job_id, timeout)` against the wait detach channel and
the turn cancel token:

- **Detach wins**: do **not** call `suppress_notification`; do **not**
  `unsubscribe` (unsubscribing would cancel the job if the session is the last
  interested party). Return `Ok(ToolResult)` immediately with content JSON:

  ```json
  {"job":"job_...","ticket":12,"lane":"cargo:...","status":"running","background":true,"notify":true,"waitID":"wait_..."}
  ```

  and metadata `{waitID, job, ticket, lane, status:"running", background:true,
  notify:true, subscribed:true}`. `apply_tool_outcome` persists the tool part as
  `Completed` with that metadata; the wait remains `detached` until the job
  reaches terminal state, then settles `completed|failed|cancelled`. The
  completion notification arrives through the existing durable inbox
  `<job-completed ...>` with deterministic id `msg_job_{job}_{sid}`
  (idempotent `Conflict`).
- **Normal completion wins**: `suppress_notification`, settle
  `completed|failed` (exit code mapped), format terminal result as today.
- **Timeout wins (not detached)**: existing behavior — `unsubscribe`
  (cancel-if-last), return timeout `ToolError`, settle `timeout`.
- **Cancel**: settle `cancelled`.

#### 4.2.4 Foreground subagent behavior

Preserve the watcher handoff: when the wait detaches, `finish_foreground`
spawns the existing watcher and returns immediately with metadata
`{waitID, sessionID, status:"running", background:true}` (keeping the existing
`sessionID` + `status` keys for UI/compat). The wait stays `detached` until the
watcher delivers the outcome via the durable inbox; the watcher settles the
wait terminal. Watchers never get detach channels; a watcher-triggered delivery
is a terminal settle. Explicit background spawn/continue/partition keeps
returning immediately (wait registered `detached`).

#### 4.2.5 HTTP and SSE

- **Preserve** `POST /api/session/{sid}/background`: no body; 404 for a missing
  session; 503 `runtime_unavailable` when runtime is absent; 204 empty on success
  or no-op; idempotent.
- **Add** `GET /api/session/{sid}/waits` → `200 {"waits":[WaitInfo,...]}`
  containing active waits (`foreground` and `detached`) in creation order; 404
  missing session; 503 runtime unavailable.
- **Add** ephemeral SSE event `session.wait.updated` (v1, not durable):

  ```json
  {"sessionID":"ses_...","wait":{"id":"wait_...","sessionID":"ses_...","toolCallID":"call_...","kind":"shell","targetID":"job_...","canBackground":true,"status":"foreground","created":1760000000000}}
  ```

  Emitted on register, detach and settle. Values use the same wire enum strings
  as `WaitInfo`. UI reconnect resyncs via `GET /waits`. Shipped P1 mirrors
  `wait.registered`, `wait.detached`, `wait.settled` and
  `wait.background_requested` into the mission ledger (`mission/waits.rs`,
  ledger-only `durable=false` payloads).

#### 4.2.6 UI behavior (P0)

Server waits become the source of truth. The client fetches
`GET /api/session/{sid}/waits` and folds `session.wait.updated`:

- **blocking** = waits with `status: "foreground"`.
- Background button enabled iff any foreground wait has `canBackground: true`.
- **tasks** = `detached` waits (shell/subagent) + running child sessions with no
  foreground wait + durable tool-part metadata fallback only when the wait
  registry has no entry for that tool call (legacy pre-upgrade rows or after a
  restart with an empty registry): `{job, status:"running"}` for shell,
  `{sessionID, status:"running"}` for subagent. Because background tool parts
  persist `metadata.status: "running"` permanently in SQLite and `WaitManager`
  drops settled waits from active snapshots, the fallback resurfaces a
  `subagent` entry only while its session exists with `status === "running"`,
  and a `shell` entry only while a matching shell reports `status === "running"`
  — preventing settled `organizer`/subagent/shell work from reappearing after
  reload, restart, or a missed ephemeral `session.wait.updated` event.
- Removed message-history scanning for blocking decisions (`background.ts`
  `history` walk) and removed the `primary()` no-op gate (`model.ts`) so the
  command/button works for root **and** child/worker sessions, scoped to that
  session's waits. `waits.ts` derives `pending|server|legacy` sources: a valid
  GET response flips to `server`, a missing route/405 becomes `legacy`, a `404
  SessionNotFoundError` is treated as empty waits, and 503/transport errors keep
  the current source.
- Hint visibility comes from server wait truth; POST errors show a toast; no
  optimistic state mutation.

**Shipped notes and residuals (P0-2 + P1 reconciliation).** `WaitManager` stays
in-memory (cleared on restart); since P1 the register/detach/settle transitions
and `request_background` are mirrored as durable `wait.*` mission_event rows
(`escape-runtime/src/mission/waits.rs`) and checkpoints include `activeWaits`.
Production `<job-completed>` delivery is the host `oc-cli::job::BusJobEvents`
bridge (`oc-cli/src/job/delivery.rs`); the P1 bridge fix (`423510c`) closes the
foreground/detach suppression race with a bounded grace and is verified by
`oc-cli/tests/detached_shell_notification.rs`.
Untracked `spawn_watcher` (`write.rs`/talk replies) does not register waits. UI
activity-chip stop for a detached shell still calls the old shell-remove API
because no generated job-cancel client method exists.

**Tests (P0-2 — shipped).**
- Runtime/HTTP: detach returns promptly, job continues, notification delivered,
  durable tool-part metadata present, wait settles on job terminal.
- Subagent detach watcher handoff and metadata keys.
- Parallel waits in one turn all detach; timeout vs detach race is first-wins;
  repeated detach is idempotent; idle/404/503/204 compat.
- Child session detach acts on its own waits only.
- UI unit tests for server-wait derivation and legacy metadata fallback.

### 4.3 Verification ledger, classification and scoping (P0-3 — shipped)

**Pre-P0 behavior (historical defect, fixed in Wave B).** Verification recognition lived in
`turn/verify/shell_verify.rs:9-107` with `split_shell_pipeline_segments`
(`shell_split.rs`) and `tokenize_shell` + `strip_command_wrappers`
(`shell_parse.rs:9-64`: env assignments, `command`, `time`, `nohup`, `env`,
`nice`, `timeout`). It handles `-c`/short clusters through
`extract_shell_c_script`. It does **not** see `flock`, `xargs`, scripts
(`./verify.sh`, `bash script.sh`), or nested command substitution.
Evidence is volatile: `TurnStats` (`turn/stats.rs:8-28`) resets each turn;
`SupportReliabilityState` (`runtime/reliability/state.rs:5-17`) is keyed by the
tree root in memory, any pass clears all unverified files, and it dies on
restart. The nudge (`turn/run/after.rs:143-195`) caps at 2 per turn and builds a
radar whose root is `turn.directory` (`escape-tools/src/code_map/radar/mod.rs:104-175`),
which can be `/root` for a repo in a subdirectory.

**Shipped behavior (Wave B, P0-3 — commit `1483192`; `0019_verification_ledger`
from `4501e7b`).** Modules live in `crates/escape-runtime/src/turn/verify/`:
`derive.rs` (`record_mutation_groups`, `record_verification_observation`,
`derived_unverified_states`, `record_verification_nudge`), `repo.rs`
(`resolve_repo_root`, `snapshot_hash`, `group_changed_files`), `shell_parse.rs`
(`strip_command_wrappers`, `extract_flock_command`, `extract_shell_c_script`,
`xargs_command_start`, `tokenize_shell`), `shell_verify.rs`
(`is_verification_command`), `shell_scripts.rs`, `shell_override.rs`
(`VerificationOverride`, `verification_override`; `verify::command_is_verification`),
`nudge.rs` (`build_repo_verification_nudge`), `shell_split.rs`, `shell_metadata.rs`,
`heredoc.rs`, `shell_nested.rs`. Wiring: `turn/tools/run/post_edit.rs` records
mutation groups, `turn/tools/run/verification.rs` records shell/job/lane terminal
observations (job id resolved via `JobService`; pending/running skipped; metadata
override honored), `turn/run/after.rs` nudges only from ledger-derived per-repo
state, `turn/stats.rs` now carries only `tool_calls`/`tool_text`, and
`crates/escape-tools/src/code_map/radar/mod.rs` resolves `/root` cwd to the nearest
repo marker and filters radar suggestions to that repo root/files.

**Behavior (specified in Wave A; shipped in Wave B).**

#### 4.3.1 Shared classification

Extend the shared shell parser/tokenizer (single implementation in `escape-tools`,
used by both the runtime classifier and the executor):

| Wrapper form | Handling |
|---|---|
| `flock [flags] <lockpath> <command...>` | flags `-c`/`-w`/`-n`/`-x`/`-s`/`--` skip; the lock path is an operand (also a protected-path check input); recurse on the remaining command. |
| `timeout [flags] <duration> <command...>` | existing stripping, extended to `--preserve-status`/`--kill-after`/`-k`/`-s`. |
| `env [assignments] [-u VAR]... [--] <command...>` | assignments and options stripped, recurse on command. |
| `nice [-n N|--adjustment=N] <command...>` | strip options, recurse. |
| `bash\|sh\|zsh\|dash -c '<script>'` and short clusters (`-lc`, `-ec`, `-xec`) | recurse into the script string. |
| `xargs [opts] [placeholder] [command...]` | strip options/placeholder; classify the trailing command if present. |
| Pipeline/segment structure `;`, newline, `&&`, `\|\|`, `&`, `\|` | every segment analyzed; verification counts only when a substantive segment matches. |
| `cargo` | existing `test\|check\|clippy\|build\|nextest` + `fmt --check` with toolchain/options. |
| Scripts | executable script paths (`scripts/...`, `./verify.sh`, `bash scripts/verify.sh`) are recognized when they match a configured recipe command or configured verification script; a manifest recipe is authoritative. |
| Pipeline continuation | Piped stream shapers after an allowed segment (`cargo test 2>&1 \| tail -n 20`, `git log \| head -n 20`) remain allowed, matching the permission pipeline rule. |

Job/tool metadata can override inference:

```jsonc
// job.metadata_json or tool metadata
{ "verification": true, "repoRoot": "/abs/repo", "snapshotHash": "sha256:...",
  "scope": "root", "paths": ["src/a.rs"], "recipeID": "verify-unit" }
```

When `verification: true` is present, the command is treated as verification
for the given scope/root/snapshot even if parsing cannot classify it.

#### 4.3.2 Repo root and snapshot hash

- `repo_root` resolution order: manifest repo root containing the path/command
  → recipe `cwd` → command `workdir` or `cd` prefix → nearest ancestor of the
  changed files/workdir containing `.git`, `Cargo.toml`, `pyproject.toml` or
  `package.json`. A bare parent such as `/root` is never chosen merely because
  it is the cwd.
- `snapshot_hash` is a deterministic digest (SHA-256) over sorted
  `(repo-relative path, content digest)` of dirty/untracked code files in that
  repo root. With no VCS available, it falls back to ledger-tracked mutated
  files. It is stable when code is unchanged and changes on any code mutation.
  The hash is computed at record time and stored on the verification row and
  event; it is never recomputed later for an old record. Shipped caveat: the
  snapshot is built from ledger-tracked mutation files plus explicit extra files
  (content SHA-256), not a full VCS worktree scan; script recognition remains a
  conservative keyword fallback when no manifest recipe applies (P1 recipe loader
  and P2 full manifest shipped; `load_workspace_manifest` supplies repo roots
  and live/protected paths while verification scoping stays recipe/repo based).

#### 4.3.3 Durable ledger (migration `0019_verification_ledger`)

Event-sourced: each record is written as a durable event and projected in the
same SQLite transaction. `verify_on_stop` reads the ledger, **not**
`TurnStats` or in-memory `ReliabilityState`.

Events (durable v1):

```rust
// verification.recorded
pub struct VerificationRecorded {
    #[serde(rename = "sessionID")] session_id: String,
    id: VerificationId,                 // "ver_..."
    #[serde(rename = "repoRoot")] repo_root: String,
    #[serde(rename = "snapshotHash")] snapshot_hash: String,
    scope: VerifyScope,                 // "root" | "subtree" | "paths"
    #[serde(skip_serializing_if = "Option::is_none")] paths: Option<Vec<String>>,
    command: String,
    #[serde(skip_serializing_if = "Option::is_none")] #[serde(rename = "recipeID")] recipe_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] #[serde(rename = "jobID")] job_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] #[serde(rename = "toolCallID")] tool_call_id: Option<String>,
    source: String,                     // shell|job|lane|recipe|subagent
    status: VerifyStatus,               // passed|failed|timeout|cancelled
    #[serde(skip_serializing_if = "Option::is_none")] #[serde(rename = "exitCode")] exit_code: Option<i32>,
    #[serde(skip_serializing_if = "Option::is_none")] #[serde(rename = "durationMs")] duration_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")] #[serde(rename = "failureSignature")] failure_signature: Option<String>,
}
// verification.nudge (durable v1)
pub struct VerificationNudge {
    #[serde(rename = "sessionID")] session_id: String,
    #[serde(rename = "repoRoot")] repo_root: String,
    #[serde(rename = "snapshotHash")] snapshot_hash: String,
    #[serde(rename = "blockerKey")] blocker_key: String,
    count: u32,
}
```

Shipped P1 adds durable `verification.queued` and `verification.started`
(`payload/verification.rs`) for async recipes; the store projection upserts
`verification_record` rows with source `recipe`. Tables `verification_record`
and `verify_nudge` are specified in Section 7.2.

#### 4.3.4 Derived unverified state and nudge policy

- For each `(mission/root, repo_root)`, **unverified** = current dirty code files
  minus the union of files covered by passed verifications at the current
  `snapshot_hash`. `scope: "root"` covers the whole repo; `scope: "subtree"` and
  `scope: "paths"` cover the listed path prefixes/globs. Valid subtree evidence
  recorded by any session in the tree counts for the root. A root session with
  no shell satisfies its changed files when subtree evidence covers them.
- **No nudge** when the snapshot is unchanged and verified, or when no code
  mutation exists.
- A failed verification is a **blocker**. Repeated blocker signatures for the
  same snapshot are capped at **2 nudges** per
  `(session, repo_root, snapshot_hash, blocker_key)` using the durable
  `verify_nudge` counter; after the cap, no nudge until the snapshot changes or
  the user/observer explicitly acts (e.g. a repair or new prompt).
- A pending/running async verification (P1 shipped) suppresses the nudge.
- Radar (suggested tests) is produced only when unverified, scoped to the
  changed files' repo root and changed files. Unrelated repo tests are not
  suggested.

**Shipped notes and residuals (P0-3).** Durable `mutation.recorded` is emitted
from post-edit mutation groups; `verification.recorded`/`verification.nudge`
carry the repo/snapshot/scope/coverage fields above and project to
`verification_record`/`verify_nudge`. Shipped P1 adds pending/running suppression
and idempotent auto-enqueue of configured async recipes; failed same-snapshot
evidence keeps its delivery claim so the nudge cap applies instead of re-running
endlessly. Failed-verification supersession uses `created >=` ordering
(same-millisecond pass/fail ordering heuristic).

**Tests (P0-3 — shipped).** Wrapper classification corpus (`flock`, `timeout`, `env`,
`nice`, `bash -lc`, `sh -c`, `xargs`, scripts, pipeline); repo root with `/root`
cwd; snapshot stable/change; verification in repo B does not clear repo A;
subtree evidence without root shell; unchanged code no nudge; blocker cap stops
the loop; radar scoping; durable ledger survives `Harness::restart`.

### 4.4 Progress-aware liveness and non-destructive repair (P0-4 — shipped)

**Pre-P0 behavior (historical defect, fixed in Wave B).** `FlightStrip`
(`crates/escape-observer/src/registry/strip.rs:193-196`) was overdue when monotonic
elapsed since start ≥ `intervene_s`. The observer's `last_activity_ms`
(`crates/escape-observer/src/engine/run.rs:27-90,256`) updated only on observe
start/settle, host flags and model-call admission; it was blind to streaming
deltas, tool stdout, job log writes and sub-child steps. The verdict ladder
jumped from inspection to destructive repairs (`cancel_tool`, `restart_subagent`,
`compact_context`), and `crates/escape-runtime/src/observer/repair.rs` refused
`retry_tool` with "not wired into runtime yet".

**Shipped behavior (Wave B, P0-4 — `628d3a8` observer, `0b81db5` runtime).**

Observer side (`crates/escape-observer`):
- `FlightStrip.last_progress_ms: Option<i64>` (default `None`, legacy JSON
  compatible) with `progress_base_mono_ms` = `max(started_mono_ms,
  last_progress_ms)`, `progress_elapsed_mono_ms`, and progress-aware
  `is_overdue`/`remaining_ms`/`deadline_mono_ms` (published `elapsed_*` stays
  age-since-start).
- `ObserverEngine::note_progress(session_id, call_id: Option<&str>)`
  (`engine/run.rs`) uses the monotonic clock, no DB/network writes, updates
  matching running strips (or all running strips of the session when
  `call_id=None`), refreshes root `last_activity_ms`/`progress_ms`, clears
  snoozes and starts a new ladder epoch. `ExpectationRegistry` adds
  `note_progress`/`roots_for_session`.
- `ObserverConfig` adds `hard_no_progress_s` (default `0` → `2 × intervene_s`
  for a tool strip; 120 s for a session target) and `hard_deadline_s` (default
  `0` disabled), with `hard_no_progress_ms(intervene_s)` and
  `hard_deadline_ms()`.
- `RepairKind` adds `Notify`, `Steer`, `Requeue`, `Checkpoint` plus
  `is_destructive()`/`is_ladder_non_destructive()`; `Requeue` and legacy
  `RetryTool` parse to the same requeue step; destructive kinds are limited to
  `CancelTool`/`RestartSubagent`/`CompactContext` (runtime `Interrupt` is
  enforced runtime-side).

Runtime side (`crates/escape-runtime`):
- `Runtime::note_progress` (`runtime/liveness.rs`, public) throttles ≤ 1/s per
  `(source, session, call)` with no DB writes and forwards to
  `ObserverEngine::note_progress` plus cached parent/peer/root ancestors.
  Sources: stream deltas (`turn/stream/events.rs`, source `stream`),
  `report_tool_progress`/`apply_tool_progress` (source `tool`), step boundaries
  (`step`/`turn`), and `ProcessJobRunner` log-growth polling (source `job`,
  weak store→runtime registry in `note_progress_for_store`).
- `RepairCommand` adds `Notify {session_id, text}`, `Steer {session_id, text}`,
  `Requeue {target, note}`, `Checkpoint {session_id}`; `RetryTool`/`Requeue` map
  to idempotent requeue (`observer/repair_worker/{targets,ladder,requeue,destructive}.rs`).
  `Notify` writes a durable `observer` inbox row with `Delivery::Queue` (no wake,
  no interruption); `Steer` uses `Delivery::Steer`; `Requeue` requeues failed jobs
  and retryable failed tool calls, refusing non-idempotent tools and falling back
  to `Notify`; `Checkpoint` writes `observer.repair`.
- Destructive handlers run `destructive_guard`: duplicate suppression per
  target/epoch within `observer.budget_window_ms`, active descendant rejection
  for parent/coordinator CancelTool/Interrupt/RestartSubagent, prior
  non-destructive ladder attempt (or scheduler hard window/deadline), and a
  durable checkpoint committed and awaited via `Runtime::write_checkpoint`
  (`runtime/checkpoint.rs`, `CheckpointInfo {id, created}`, re-exported from
  `escape-runtime`) before acting. Checkpoint write failure (fault seam
  `inject_checkpoint_failure`) aborts the destructive action and falls back to
  durable `Notify`. Observer validates the ladder timing/hard window; runtime
  enforces feasibility, duplicate/descendant/attempt guards, and checkpointing.

**Behavior (specified in Wave A; shipped in Wave B).**

#### 4.4.1 Progress heartbeats

Add a throttled runtime → observer activity heartbeat (`≤ 1/s` per source, no
DB writes, coalesced into a monotonic `last_progress_ms` per session and per
tool call). Sources:

- model stream deltas (first delta per interval);
- tool output chunks and job log writes (`ProcessJobRunner` output reader);
- `report_tool_progress` / `apply_tool_progress`;
- subagent child step and tool activity (propagated to the parent's strip);
- step boundaries.

`FlightStrip` gains `last_progress_ms`. A strip is overdue when elapsed since
`max(started, last_progress_ms)` ≥ `intervene_s`. The global `stall` condition
uses last activity including tool/job progress. Consequences: a progressing
build or long tool is never overdue/cancelled; a genuinely silent tool still
becomes overdue. No new wire message is required (internal observer/runtime
channel); the observer host hooks forward progress ticks.

#### 4.4.2 Non-destructive repair ladder

Extend observer verdict validation and runtime `RepairKind` / `RepairCommand`
with:

| Ladder step | Repair | Effect |
|---|---|---|
| 1 | `Notify` (new) | Durable observer note / inbox message to the target session or parent; no interruption. |
| 2 | `Steer` | Inject guidance at the next step boundary (peer/observer inbox, materialized). |
| 3 | `Requeue` | Wire and implement `retry_tool` as an idempotent requeue for jobs/tools. Non-idempotent tools refuse and fall back to `Notify`. |
| 4 | `Checkpoint` | Write a durable `checkpoint.created` (trigger `observer.repair`) and await commit. |
| 5 | destructive: `CancelTool`, `RestartSubagent`, `Interrupt`, `CompactContext` | Only after the conditions below. |

Destructive repairs are accepted only when **all** hold:

1. No progress for the hard window beyond the escalation interval (progress
   resets the timer; the hard window is strictly larger than `intervene_s`).
2. At least one non-destructive attempt (`notify`/`steer`/`requeue`) is recorded
   for that target/epoch, or a hard deadline has expired.
3. For a coordinator/parent session with any active child/descendant, a cancel or
   interrupt of the **parent** is rejected; only the offending child may be
   targeted.

Before any interruption, restart, compaction or cancel, the runtime writes a
durable checkpoint (`checkpoint.created`, trigger `observer.repair`) and awaits
its commit. If the checkpoint fails, the destructive action is refused: the
receipt is recorded as refused and the repair falls back to `Notify`. Repair
receipts and audit stay durable (`observer_repair` plus ledger). `runtime
retry_tool` no longer returns "not wired". Shipped checkpoint payloads are
durable `checkpoint.created` v1 `{sessionID, checkpointID, missionID?, trigger,
step?, state}` projected into `mission_checkpoint` (`state` carries the full
typed mission state from P1, including `activeWaits` and resolved `missionID`
when a mission exists; see §5.1.3). Notify queue semantics: `Delivery::Queue`
without wake; duplicate suppression resets on progress or budget-window expiry.

**Tests (P0-4 — shipped).** A progressing tool survives past `intervene_s`; a silent tool
escalates notify → steer → requeue → checkpoint then cancel; a checkpoint row
exists before cancel/restart/compact; a coordinator with an active child refuses
parent interrupt; duplicate destructive repairs are not emitted.

### 4.5 Capability preservation and structured denials (P0-5 — shipped)

**Pre-P0 behavior (historical defect, fixed in Wave B).** Complex Level ≥ 2 sets
`ComplexFlag::restricts_root_tools()` (`escape-config/src/flags.rs`), which strips
`read, write, edit, patch, symbol_edit, glob, grep, code_intel, code_map, shell,
job, lane` from the primary root in `session/instructions.rs:7-27`,
`session/refresh.rs:208-222`, `compaction/inbox.rs:312-331`,
`pressure.rs:52-76`, the execution guard
`turn/tools/run/execution.rs:47-66` (`ComplexModePolicyError`), the ACP hook
(`escape-server/src/data/antigravity_acp/turn_hook/hook.rs:118-124`) and the MCP
bridge (`turn/mcp_bridge.rs:111,236`). Denials were plain strings with no
reason code, alternative, or event.

**Shipped behavior (Wave B, P0-5 — commit `d8fadcc`).**

- `turn/session/instructions.rs::is_complex_root_restricted_tool` now matches
  only `write | edit | patch | symbol_edit`; `read/glob/grep/code_intel/
  code_map/shell/job/lane` and orchestration/plan/verify/coordinate tools stay
  on primary roots at every Complex level/role/flag/depth. Stripping sites
  (`session/refresh.rs`, `compaction/inbox.rs`, `pressure.rs`, execution guard,
  MCP bridge, ACP hook) use the narrowed predicate; primary instructions include
  the capability-preservation block.
- `turn/session/resolve.rs` + `turn/permissions/plan.rs::has_resource_scoped_allow`
  keep a tool visible when any non-shadowed resource-scoped `allow` exists:
  `organizer` keeps `job`/`lane` visible (queue remains denied by authorization;
  status succeeds).
- Builtin shell-search denies stay for `explore` and `heavy`, rationale
  documented on `push_shell_search_denies` in `crates/escape-config/src/agents/mod.rs`;
  piped stream shapers (`cargo test 2>&1 | tail -n 20`, `git log | head -n 20`)
  remain allowed and a session permission override can allow.
- `turn/permissions/denial.rs` builds structured `PolicyDenial` for
  `protected_artifact` (sandbox `pre_tool_use_secret_guard_denial`),
  `permission_rule_denied`, `user_denied`, `shell_search_builtin_deny`,
  `external_directory_denied`, `shell_guard_denied`, and
  `complex_side_effect_denied` (delegate `organizer` alternative). The failed
  tool-part metadata carries `metadata.policy`; the model-visible error gets an
  idempotent `[reason_code=<code>; <alternative.description>]` suffix; durable
  `policy.denied` v1 is emitted once per denied call (`missionID` omitted in
  P0; resolved from the active mission since P1). `capability_not_in_profile`
  is shipped in the P1 broker (`capability/denial.rs`); `live_path_protected` is
  shipped in P2 (`capability/denial.rs` + `capability/manifest.rs`, source
  `manifest_live_path`, alternative job deploy).
- MCP bridge (`turn/mcp_bridge.rs`) normalizes secret/complex/auth/shell-guard
  denials to `ToolError` with suffixed message + `metadata.policy` and emits
  `policy.denied`; direct tools (`shell/job/lane`) stay exposed at L4 when
  `directTools=true`. ACP parity: `AcpSessionPolicy.restrict_direct_tools=false`
  (`crates/escape-server/src/data/antigravity_acp/turn_hook/hook.rs`; type in
  `crates/escape-antigravity/src/acp/manager/types.rs`) removes the blanket direct
  block; the server ACP hook (`crates/escape-server/src/data/antigravity_acp/turn_hook/permissions.rs`)
  rejects only side-effecting mutation permissions with structured
  `complex_side_effect_denied` tracing fields, while native read/run_command
  and core MCP tools are allowed. Residual risk: with `restrict_direct_tools=false`
  the local CLI MCP exposes mutation tools; enforcement relies on the ACP
  permission hook rejecting those mutation tool names (covered by bridge/hook
  tests; P1 broker/PDP in `capability/pdp.rs` now evaluates the mission
  capability profile before Complex, while the native ACP hook remains
  tracing-only).
- CLI stdio bridge surfaces the suffixed message only; its text layer does not
  forward `metadata.policy` (residual).

#### 4.5.1 Preserve primary core capabilities

- The restricted list at Complex Level ≥ 2 shrinks to **side-effecting direct
  mutation tools only**: `write`, `edit`, `patch`, `symbol_edit`. Their denial
  is structured `complex_side_effect_denied` with a delegate alternative
  (`agent: "organizer"`).
- Primary core capabilities are never removed by Complex level, role, flags or
  depth: `read`, `glob`, `grep`, `code_intel`, `code_map`, `shell`, `job`,
  `lane` stay available at the primary root. `shell` remains available for
  read/verify/build/git; mutating shell commands are governed by the normal
  permission/sandbox pipeline. Orchestration/goals/boxes/skills always stay.
- Fix the tool-list filter (`build_session_tools`,
  `session/resolve.rs:154-193`) so resource-scoped allows keep tools visible
  where intended (e.g. `organizer` keeps `job`/`lane`).
- Non-primary builtin role restrictions remain unchanged (for example
  `explore` stays read-only, `foreman` keeps no edit tools).

#### 4.5.2 Builtin shell-search denies (reviewed and retained)

The builtin denies for shell-based search (`rg, grep, fgrep, egrep, find, fd,
cat, bat, head, tail, sed, awk, ls, tree, nl` and `{bin} *` added by
`push_shell_search_denies` in `escape-config/src/agents/mod.rs:203-211`) are
reviewed and **retained** for `explore` and `heavy`, with documented rationale:

- `explore` has structured `read`/`glob`/`grep`/`code_intel`; shell search
  bypasses sandbox/truncation controls and produces unbounded output in a
  read-only subagent.
- `heavy` keeps untruncated `read` and the structured search tools, plus `shell`
  for builds/tests/git; shell search is redundant and encourages context blowup.
- Piped stream shapers after an allowed command (`cargo test 2>&1 | tail -n 20`,
  `git log | head -n 20`) remain allowed by the existing `shell_action_effect`
  rule.
- A session permission override can allow explicitly; the denial carries the
  structured reason/alternative below.

#### 4.5.3 Structured denial types

```rust
// escape-types
pub struct PolicyAlternative {
    pub kind: String,    // "tool" | "delegate" | "permission" | "none"
    pub description: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")] pub agent: Option<String>,
}
pub struct PolicyDenial {
    pub reason_code: String,       // snake_case code below
    pub action: String,
    pub resource: String,
    #[serde(skip_serializing_if = "Option::is_none")] pub tool: Option<String>,
    pub alternative: PolicyAlternative,
    pub message: String,
    pub source: String,            // sandbox|capability_profile|builtin|agent|session_rule|saved_rule|complex|user
}
```

Frozen `reasonCode` values and alternatives:

| `reasonCode` | Meaning | Default alternative |
|---|---|---|
| `permission_rule_denied` | Agent/session/saved permission rule denied | `{kind:"permission", description:"..."}` |
| `user_denied` | User rejected permission ask | `{kind:"permission", ...}` |
| `shell_search_builtin_deny` | Builtin role shell-search deny (`explore`, `heavy`) | `{kind:"tool", tool:"code_intel", description:"Use code_intel/read/glob/grep for search."}` |
| `protected_artifact` | Sandbox protected marker | `{kind:"none", description:"Protected credential artifacts cannot be accessed by tools."}` |
| `shell_guard_denied` | Shell hardline/interceptor | `{kind:"none", ...}` |
| `external_directory_denied` | Path outside allowed roots | `{kind:"permission", ...}` |
| `complex_side_effect_denied` | Complex Level ≥ 2 mutation restriction | `{kind:"delegate", agent:"organizer", description:"Delegate the edit."}` |
| `capability_not_in_profile` | P1 (shipped): action not in mission capability profile, deploy, or protected path | `{kind:"delegate", agent:"organizer", ...}` |
| `live_path_protected` | P2 (shipped): manifest live/protected path or DB sidecar | `{kind:"tool", tool:"job", description:"Use Safe deploy (job deploy)."}` |

Attachment and event:

- On failure, `ToolState::Error.metadata.policy` carries the JSON `PolicyDenial`.
- The error message appended to the model-visible error includes
  `reason_code` and the remediation text (for example:
  `Permission denied ... [reason_code=shell_search_builtin_deny; use code_intel/read/glob/grep]`).
- Emit durable event `policy.denied` v1 on `/api/event`:

  ```json
  {"sessionID":"ses_...","assistantMessageID":"msg_...","toolCallID":"call_...","tool":"shell","action":"process.exec","resource":"rg foo","reasonCode":"shell_search_builtin_deny","alternative":{"kind":"tool","tool":"code_intel","description":"Use code_intel/read/glob/grep for search."},"message":"...","source":"builtin"}
  ```

  Optional fields (`assistantMessageID`, `toolCallID`, `missionID`) are omitted
  when absent. Shipped P1 also writes the row into `policy_denied`/ledger and
  mirrors it into `mission_event` when a mission resolves.
- The MCP bridge normalizes flat denials into the same `PolicyDenial` shape
  (tool/action/resource where known); the CLI stdio bridge carries the suffixed
  message only (metadata not forwarded by the existing CLI text layer).

**Tests (P0-5 — shipped).** L4 root retains core tools and can read/verify while the
edit family is denied with structured reason/alternative; ACP/MCP bridge parity;
`policy.denied` event + `metadata.policy`; builtin deny review tests; existing
permission deny tests updated for reason/metadata.

## 5. P1 — Durable ledger, broker, async verification, continuity

**Status: P1 is implemented and shipped in Wave C** (commits `bf21f8a`
types/store/schema, `00e41f3` runtime service/checkpoints/routes, `423510c`
recovery/resume/detached-shell bridge, `0ecaf34` capability broker/PDP,
`f79e716` async verification, `9970e89` step budget/compaction, `4821bab`
durable provider retry). P1 turns the P0 point fixes into a single durable
model: the ledger is migration `0020_mission_ledger`; capability decisions move
into one PDP; async verification uses the job conveyor; step/compaction/provider
continuity is mission-aware. Shipped details below are normative; P2 (§6) is
shipped too.

### 5.1 Mission/Work Ledger

**Shipped (Wave C, `bf21f8a` + `00e41f3` + `423510c`).** Migration
`0020_mission_ledger` (`crates/escape-store/src/schema/extensions.rs`,
`MISSION_LEDGER`; `column_guard: None`) creates `mission`, `mission_event`,
`mission_plan_node`, `policy_denied`, `mission_delivery`; the `0019` tables
`mission_checkpoint`, `mutation_record` and `verification_record` are reused
as-is. Store service
`crates/escape-store/src/mission/{mod,types,repo,events,plan,audit}.rs` exports
`MissionRow`, `NewMission`, `MissionUpdate`, `MissionEventRow`,
`NewMissionEvent`, `PlanNodeRow`, `NewPlanNode`, `PolicyDeniedRow`,
`MissionDeliveryRow` and `create_mission`, `get_mission`, `active_mission`,
`latest_mission`, `update_mission`, `append_mission_event`, `mission_events`,
`upsert_plan_node`, `set_plan_node_status`, `list_plan_nodes`,
`insert_policy_denied`, `list_policy_denied`, `claim_delivery`,
`list_deliveries`, `count_delivery_prefix` (literal prefix). Projections live in
`crates/escape-store/src/event/project_mission.rs` in the event transaction:
mission resolution uses payload `missionID` else the active mission for the
session root; resolved mission events mirror into `mission_event` (same event
id, dense seq, duplicate id ignored); `verification.queued`/`.started` upsert
`verification_record` rows (`status` `queued`/`running`, source `recipe`,
preserving existing command); `policy.denied` inserts the `policy_denied` audit
row; `mutation.recorded`, `checkpoint.created` and `verification.nudge` resolve
and mirror the mission.

Runtime service
`crates/escape-runtime/src/mission/{mod,lifecycle,events,plan,waits,checkpoint_state,mutation}.rs`
exports `default_capability_profile()` (version 1, all 9 actions, no protected
paths), `default_budget()` (`{"maxAutoExtensions":2}`), `MissionRepoState`, and
`Runtime` methods `active_mission`, `mission_for_session`,
`ensure_active_mission`, `set_mission_status`, `sync_mission_from_goal`,
`mission_checkpoint`, `append_mission_event`, `mission_events`,
`update_mission_goal`/`constraints`/`capability`/`budget`/`watermarks`,
`delegate_capabilities`, `upsert_plan_node`, `set_plan_node_status`,
`list_plan_nodes`, `mission_unverified_states`. Root turns auto-create/reuse the
active mission (`ensure_turn_mission`), tool paths ensure a mission exists
(`ensure_tool_mission`), paused latest missions resume, and a terminal/blocked
latest mission opens a new epoch with `parent_mission_id` (prior row
immutable). Objective = explicit non-empty prompt (max 400 chars + `…`), else
root session title, else `"Untitled mission"`. Transitions enforce the §9.2
graph via `oc_types::MissionStatus::can_transition_to` (same status is an
idempotent no-op; invalid transitions return `StoreError::Invalid`), append a
dense `mission.status.changed` and write a best-effort checkpoint trigger
`status`. Wait register/detach/settle and `wait.background_requested` mirror
through `mission/waits.rs` only when an active mission resolves.

#### 5.1.1 Event-sourced model

`mission_event` is the append-only log with dense per-mission `seq`
(`UNIQUE(mission_id, seq)`). Typed kind list (all shipped: P1 kinds plus P2
`deploy.phase`, appended directly as ledger-only `durable=false` mission events):

```
mission.created              mission.status.changed        mission.goal.updated
mission.constraints.updated  mission.capability.updated    mission.capability.delegated
mission.budget.updated       plan.node.upserted            plan.node.status.changed
checkpoint.created           mutation.recorded             verification.queued
verification.started         verification.recorded         verification.nudge
policy.denied                wait.registered               wait.detached
wait.settled                 wait.background_requested     deploy.phase
```

Each kind has a typed payload in `escape-types` with `impl_event_payload!`.
Mission/plan payloads (`payload/mission.rs`, `payload/plan.rs`) and `wait.*`
payloads (`payload/wait.rs`) are `DURABLE=false` v1 ledger-only: the runtime
calls `append_mission_event` directly and they are not emitted to the session
event log. Durable wire events (`verification.recorded`/`.nudge`/`.queued`/
`.started`, `policy.denied`, `checkpoint.created`, `mutation.recorded`) stay in
the `event` table/SSE stream and are mirrored into `mission_event` from the
same SQLite transaction when a mission resolves. Mission state is read from the
ledger and session wire replay from `event`.

Mission states: `active | paused | blocked | completed | failed | cancelled`.
Transitions:

- `active -> paused | blocked | completed | failed | cancelled`
- `paused -> active | cancelled`
- `blocked -> active | failed | cancelled`
- terminal states (`completed`, `failed`, `cancelled`) are absorbing.

Plan node states: `pending | ready | in_progress | blocked | done | failed |
cancelled`. `mission_plan_node.depends_on_json` is a DAG validated acyclic on
write.

Verification states: `queued | running | passed | failed | timeout | cancelled`
(see 5.3). Wait states are the P0 `WaitStatus` values.

A user follow-up after a terminal/blocked mission creates a new mission epoch
with `parent_mission_id` pointing at the prior immutable mission (kept for
audit). At most one `active` mission exists per `root_session_id` (partial
unique index `mission_root_active` in Section 7.3).

#### 5.1.2 Mutation capture

**Shipped P1:** successful mutations are recorded from
`turn/tools/run/post_edit.rs` (`mission::record_mutation_group`, wired with the
real tool call id from `turn/tools/run/execution.rs`) as durable
`mutation.recorded` + `mutation_record` projection (the MCP bridge exposes no
mutation tools; store projections handle policy.denied mirroring):

- tool in `write | edit | patch | symbol_edit`;
- `repo_root` and `snapshot_hash` after the mutation (same algorithm as
  `turn::verify::repo::snapshot_hash`);
- changed files (repo-relative paths), `tool_call_id`, actor/session
  (`actorSessionID = session_id`), mission resolved by store projection.

Verification outcomes record `repo_root`, `snapshot_hash`, `scope`, `status`,
`exit_code`, linked `job_id`/`tool_call_id`. Derived unverified state is
computed deterministically from the ledger (`turn/verify/derive.rs`,
`Runtime::mission_unverified_states`) and is rebuildable from `mission_event`.

#### 5.1.3 Checkpoints

**Shipped P1:** written as durable `checkpoint.created` events (projected to
`mission_checkpoint` in the same transaction) at:

- turn settle (`turn.settle`, `turn/settle.rs`; skipped on step-limited turns);
- step-limit exhaustion (`step_limit`, step = cap);
- observer repair **before** any destructive action (`observer.repair`);
- compaction pre and post (`compaction`, `turn/compaction/execute.rs`);
- kill -9 boot recovery (`recovery`, `recover/mission.rs`);
- mission status transitions (`status`, best-effort);
- explicit `POST /api/session/{sid}/mission/checkpoint` (`manual`).

Deploy runs do not write mission checkpoints; they persist `deploy_run` phase
rows and append ledger-only `deploy.phase` mission events (see §6.2).

`Runtime::write_checkpoint(session, trigger, step)` resolves the active mission
and uses `write_checkpoint_for_mission` for explicit/terminal missions;
`missionID` is the real `mis_…` id when a mission exists and `None` with the P0
session-id row fallback otherwise. `state_json` typed fields (optional fields
omitted, never `null`; `constraints`/`repos`/`activeWaits` always arrays):

```jsonc
{
  "schemaVersion": 1,
  "trigger": "turn.settle",
  "step": 42,                    // omitted when None
  "lastCommittedStep": 42,       // equals step when present
  "goal": { /* id, objective, criteria, status */ },
  "constraints": ["..."],
  "plan": { "nodes": [/* id,title,status,dependsOn,ownerSessionID? */], "currentNodeID": "pln_..." },
  "capabilityProfile": { "version": 1, "grants": [/* ... */] },
  "budget": { "stepsUsed": 42, "stepCap": 60, "extensionsRemaining": 1 },
  "repos": [
    { "repoRoot": "/repo/a", "snapshotHash": "sha256:...", "dirtyFiles": ["src/x.rs"],
      "unverifiedFiles": ["src/x.rs"], "failedVerifications": ["sig:..."] }
  ],
  "activeWaits": [/* WaitInfo */],
  "activeChildren": ["ses_..."],   // omitted when empty
  "openJobs": ["job_..."],         // omitted when empty
  "inboxWatermark": "msg_...",     // omitted when None
  "outboxWatermark": "msg_..."     // omitted when None
}
```

`currentNodeID` prefers the first `in_progress`, then `ready`, then `pending`
node. `summary`/`lastError` are reserved optional fields omitted in shipped
output. The checkpoint is the recovery anchor; the transcript remains
authoritative for message content. Tests: `tests/runtime/mission_lifecycle.rs`,
`mission_plan.rs`, `mission_mirror.rs`, `mission_wait_ledger.rs`;
`escape-server/tests/http/mission_{routes,errors}.rs`.

#### 5.1.4 Kill -9 recovery, inbox and idempotency

**Shipped P1 (C1b `423510c`, plus C3 reattach `f79e716`).** `Runtime::recover()`
returns `RecoveryOutcome { interrupted, missions, inbox_woken }`; after existing
session/tool/compaction repair and child settle it runs
`reconcile_verification_records(&sessions)` (`recover/verify.rs`: persisted
`queued` rows are left for watcher reattach; `running` rows whose restored job
is non-terminal stay, otherwise they terminalize with the same `ver_` id as
`cancelled` with `failure_signature = "restart:verification_interrupted"`
(restored interrupted/failed/missing job), or `failed` with
`restart:verification_interrupted:exit={exit}`, or `passed`), then
`reattach_verification_watchers` (C3), then `rehydrate_active_missions(&sessions)`
(`recover/mission.rs`: root sessions with an active mission load plan nodes and
the latest non-`recovery` checkpoint across the mission tree). `Runtime::start`
schedules existing active-goal recovery (`runtime:recovery_resume`) followed by
`schedule_mission_recovery_resumes(missions, interrupted, inbox_woken)`.

Mission recovery gates: only roots in `interrupted` (skips
`user`/`superseded`/`inactivity`), active mission status, root not archived and
`idleReason != "user"`, root not in `inbox_woken`, no live wakeup job
(`runtime:recovery_resume` / `runtime:auto_retry` / same-mission
`runtime:mission_resume`), root actor not running and no deliverable inbox row.
Skipped paths consume no `mission_delivery` key.

Cap and idempotency: `count_delivery_prefix("resume:{mission_id}:") >= 3` blocks
the mission (`set_mission_status(Blocked, "boot recovery crash loop cap
reached")`, writing the status event + checkpoint) instead of scheduling. The
anchor is the latest non-`recovery` checkpoint id (or `"none"`); the key
`resume:{mission_id}:{anchor}` is claimed in `mission_delivery` (`direction
"out"`, ref = anchor) **before** enqueue; a false claim skips idempotently
across restarts. The scheduled job is `JobKind::Prompt`, label
`runtime:mission_resume`, reason `Mission recovery resume ({key})`, owner/notify
root, priority 100, delay 1500 ms; its prompt names the mission, objective,
checkpoint/step and plan node and instructs not to re-execute committed tool
calls (durable assistant/tool messages are replayed). After enqueue a checkpoint
trigger `recovery` is written at the anchor step; recovery checkpoints are
excluded from anchor selection, so a second boot resolves the same key and the
claim + live-job guard block a duplicate. Existing queued-job restore,
child/background recovery and durable inbox notify are unchanged; durable
`session_inbox` rows deliver exactly once and suppress a duplicate continuation.

**Production detached-shell `<job-completed>` bridge (shipped fix):** the real
host `oc-cli::job::BusJobEvents`/`delivery.rs` delivers the detach completion to
`msg_job_{job}_{sid}`; `completion_suppressed` now checks live
`JobService::notify_on_finish` and the WaitManager shell waits instead of racing
the foreground tool (bounded grace 500 ms when a foreground wait exists, 250 ms
otherwise), so detached/background jobs deliver once and normal foreground
completions emit no notice. Verified end-to-end by
`crates/escape-cli/tests/detached_shell_notification.rs`
(`foreground_shell_detach_delivers_durable_job_completed_notice_once`,
`foreground_shell_normal_completion_skips_job_completed_notice`).

#### 5.1.5 HTTP/API (P1 — shipped)

Shipped in `crates/escape-server/src/data/session/mission.rs` (wired in
`data/session/mod.rs` + `router.rs`). `GET /api/session/{sid}/mission` → `200`:

```jsonc
{
  "mission": { "id":"mis_...", "rootSessionID":"ses_...", "parentMissionID":"mis_...", // omitted when absent
               "status":"active", "objective":"...", "constraints":[],
               "capabilityProfile":{...}, "budget":{...},
               "created":1760000000000, "updated":1760000000500 },
  "plan": { "nodes":[{"id":"pln_...","title":"...","status":"in_progress","dependsOn":[]}] },
  "unverified": [{"repoRoot":"/repo/a","snapshotHash":"sha256:...","files":["src/x.rs"],"failedVerifications":["..."]}],
  "checkpoint": { "id":"chk_...","trigger":"turn.settle","step":42,"created":1760000000500 }
}
```

Optional fields (`parentMissionID`, `failedVerifications`, `checkpoint`) are
omitted when absent; a child session resolves the root mission;
`unverified[].files` uses unverified files with dirty files as fallback.
Errors: missing session → `404 SessionNotFoundError`; existing session with no
mission → `404 MissionNotFoundError` (with `sessionID`) on both routes; runtime
unavailable → `503 ServiceUnavailableError`.

- `POST /api/session/{sid}/mission/checkpoint` (no body) → `200
  {"id":"chk_...","trigger":"manual","created":1760000000600}` via
  `runtime.mission_checkpoint(session, "manual", None)`, emitting durable
  `checkpoint.created`; same 404/503 errors.
- No new SSE channel: `policy.denied`, verification and wait events flow on the
  existing durable event stream (`/api/event`). No blocking UI change beyond P0.

**Tests (P1 ledger — shipped).** `escape-store/tests/store/mission_ledger.rs`
(`mission_crud_active_uniqueness_and_epochs`), `mission_ledger_events.rs`
(`mission_events_dense_seq_projections_and_errors`,
`mission_ledger_survives_reopen`), `mission_ledger_migrations.rs`
(`fresh_database_applies_0020_mission_ledger`,
`database_at_0019_upgrades_to_0020_preserving_earlier_checksums_and_rows`),
`mission_plan.rs` (`plan_nodes_upsert_dag_and_status_changes`),
`mission_audit_delivery.rs` (`policy_denied_rows_insert_filter_and_conflict`,
`delivery_claims_are_idempotent_and_prefix_count_is_literal`),
`mission_event_mirror.rs`, `mission_verification_projection.rs`; runtime
`tests/runtime/mission_{lifecycle,plan,mirror,wait_ledger,recovery_resume,recovery_dedup,recovery_verification}.rs`;
server `tests/http/mission_{routes,errors}.rs`; `oc-cli/tests/detached_shell_notification.rs`.

### 5.2 Capability Broker and single PDP

**Shipped (Wave C, `0ecaf34`).**
`escape-runtime/src/capability/{types,profile,pdp,rules,plan,target,denial,parse,delegation,acp,tools}.rs`
plus shared parse helpers `crates/escape-tools/src/capability*` (`capability.rs` +
`capability/{paths,lexer,invocations,shaper,git,targets}.rs`). Public
`Runtime::effective_capability_profile(session) ->
Result<EffectiveCapabilityProfile>` and
`effective_capability_profile_for_agent(session, Option<agent>)`;
`EffectiveCapabilityProfile { session_id, root_session_id, mission_id?, base,
layers: Vec<CapabilityDelegationLayer>, grants, protected_paths, has_mission,
is_primary }`.

#### 5.2.1 Vocabulary

```rust
// escape-types (shipped P1, exported at crate root)
pub enum CapabilityAction { FsRead, FsSearch, FsWrite, ProcessExec, GitRead, Verify, Delegate, Deploy, Network }
// wire strings: fs.read fs.search fs.write process.exec git.read verify delegate deploy network
pub struct CapabilityGrant { pub action: String,
                             #[serde(skip_serializing_if="Option::is_none")] pub paths: Option<Vec<String>>,
                             #[serde(skip_serializing_if="Option::is_none")] pub commands: Option<Vec<String>> }
pub struct CapabilityProfile { pub version: u32, // 1
                               pub grants: Vec<CapabilityGrant>,
                               #[serde(skip_serializing_if="Option::is_none")] pub protected_paths: Option<Vec<String>> }
```

The profile is persisted in `mission.capability_profile_json`; malformed JSON
falls back to the default full profile. Effective profile rules (shipped):

- Default grants every action with full workspace scope and no protected paths;
  the active mission's profile is the base.
- Ancestor chain root→session (`session_node.parent_id`); each ancestor's latest
  `mission.capability.delegated` event becomes a strict-intersection layer
  (action + paths/commands scopes); synthesized `grants` lists only actions
  present in every layer; the child survives spawn/depth/restart because it is
  derived from the ledger.
- Primary core actions `fs.read`, `fs.search`, `git.read`, `verify`, `delegate`
  are exempt from profile checks/Complex/per-call denials when `is_primary`
  (`primary` agent mode and role `primary`/none)
  (`EffectiveCapabilityProfile::check_intent`); non-primary children/workers are
  constrained by profile + role/session rules.
- Deploy passes only when the profile grants `deploy` AND the workspace manifest
  configures at least one service; missing grant or no configured service denies
  `capability_not_in_profile` with source `capability_profile` and delegate
  organizer alternative (the message states deploy requires a configured
  workspace manifest service). Network is profile-gated plus existing permission
  rules. Mission-profile `protectedPaths` deny `capability_not_in_profile` naming
  the protected path; manifest live/protected paths and DB sidecar patterns deny
  side-effect intents with `live_path_protected` (source `manifest_live_path`,
  alternative job deploy) as documented in §6.1.
- `subagent` input `capabilities` (array of dotted actions or
  `{action, paths?, commands?}`; empty array = no delegation; partitions inherit
  context capabilities) is validated in `subagent/spawn/**`, recorded as
  `mission.capability.delegated` before the child prompt (ensuring an active
  mission), and can be updated on continuation. Invalid input →
  `InvalidToolInput`; an action the caller does not hold → structured
  `capability_not_in_profile` via `subagent::rules::deny` (`metadata.policy` +
  one durable `policy.denied`).

#### 5.2.2 Single PDP

Shipped single decision point `capability/pdp.rs`: `PolicyContext { config,
directory, agent_id, session_rules, flags, root_restricted, profile }`,
`PdpDecision { Allow | Ask { external, checks } | Deny(PolicyDenial) }`,
`evaluate_pdp(ctx, tool, input)`. `authorize_tool_call` (tool execution and MCP
bridge) loads the profile/root restriction, calls the PDP, handles `Ask` via the
existing `PermissionHandler` loop and maps the error kind
(`complex → ComplexModePolicyError`, protected/shell_guard → `PolicyGuardError`,
else `PermissionDeniedError`).

Inputs and parsing (`escape-tools::capability`, `capability/parse.rs`): shell
segments/pipelines/comments, heredoc strip + `cat > file` → `tee` rewrite,
wrappers `env`/`timeout`/`nice`/`nohup`/`command`/`flock`/`bash|sh -c`/`eval`/
`xargs`, command substitutions, path operands and redirection writes, git read
vs write/write+network, verification classification, file/network bins, patch
target headers, `symbol_edit` targets (`preview` → `fs.read`, edit → `fs.write`),
network URLs, job queue/schedule/merge/split, job action deploy, unknown tools
→ `process.exec`; path normalization (`~`/`$HOME`), symlink canonicalization and
`**` glob matching. Shared helpers exported from `oc_tools::capability`:
`parse_shell_command`, `strip_command_wrappers`, `split_shell_pipeline_segments`,
`strip_inert_heredocs`, `tokenize_shell`, `nested_shell_commands`,
`is_piped_stream_shaper`, `git_subcommand_kind`, `classify_bin`,
`patch_target_paths`, `symbol_edit_target_paths`.

Precedence (first deciding rule):

```
sandbox protected artifact
  -> capability profile missing (non-core; capability_not_in_profile)
     / deploy gate / mission protectedPaths
  -> manifest side-effect live/protected/DB path check (live_path_protected)
  -> agent/builtin/session rule (last-match-wins; specific shell-search reason)
  -> Complex side-effect restriction
  -> shell guard / Ask / saved rule / user decision
```

Capability denial shape: reason `capability_not_in_profile`, source
`capability_profile`, dotted action, path/command resource, alternative
`{kind:"delegate", agent:"organizer", description:"Delegate the task to an
organizer or update the mission capability profile."}`. Every denial emits one
durable `policy.denied`, sets `metadata.policy`/message suffix and writes the
`policy_denied` audit row (mirrored into `mission_event`). P0 reason codes and
error kinds are preserved. ACP/MCP parity: the ACP turn hook evaluates the
capability profile before Complex and rejects with structured tracing fields
(`capability/acp.rs`), while native ACP hook denials remain tracing+reject (no
runtime handle, residual); MCP bridge/server-side runtime calls emit durable
`policy.denied` once.

#### 5.2.3 Computed tool list

Shipped `build_session_tools_with_profile`/`render_session_tools` filter by
rules (resource-scoped allow preserved) + `tool_visible_with_profile`
(`read`/`code_intel`/`skill` → `fs.read`, `grep`/`glob` → `fs.search`,
`write`/`edit`/`patch`/`symbol_edit`/`skill_write` → `fs.write`,
`webfetch`/`websearch` → `network`, `subagent` → `delegate`; `shell`/`job`/`lane`
stay listed and gate per call). Wired into refresh, compaction inbox, pressure,
MCP bridge definitions/calls; primary core tools stay listed and role
restrictions remain for non-primary.

**Tests (P1 broker — shipped).** `tests/runtime/capability_profile.rs`
(`root_child_worker_profiles_delegation_and_restart_persistence`,
`computed_tool_lists_follow_profile_and_preserve_primary_core`),
`capability_pdp.rs` (`capability_denial_emits_once_with_metadata_and_audit_row`,
`root_core_actions_survive_stripped_profiles_and_non_core_is_gated`,
`profile_scoped_write_and_patch_gating_on_paths_and_network`,
`primary_core_tools_survive_complex_l4_with_structured_mutation_denial`),
`capability_delegation.rs`
(`spawn_capabilities_are_recorded_scoped_and_denied_when_parent_lacks_action`,
`spawn_capabilities_escalation_is_denied_with_structured_policy_event`),
`escape-tools/src/capability` unit tests, ACP hook tests
(`escape-server/tests/antigravity_acp_chat`, `data::antigravity_acp::turn_hook`) and
the existing permission/config suites.

### 5.3 Async verification pipeline and recipes

**Shipped (Wave C, `f79e716` + `bf21f8a` payloads).**
`oc_config::load_workspace_recipes(start) -> Result<WorkspaceRecipes, WorkspaceError>`
(`crates/escape-config/src/workspace.rs`)
discovers `.escape-agent/workspace.json` at `start` or the nearest ancestor
(JSONC via `parse_jsonc`). Absent manifest returns `WorkspaceRecipes::default()`;
malformed JSONC/schema, duplicate repo ids/recipe ids, empty recipe id/command or
`version != 1` return `WorkspaceError::Validation`. Shapes: `WorkspaceRecipes
{ manifest_path, root, repos, verification }`, `WorkspaceRepoRecipes { id, root,
verification }`; top-level `verification` and `repos[].verification` parse into
`oc_types::VerificationRecipe` (camelCase `timeoutMs`, `async` default true,
`scope` `"root"|"subtree"|{"paths":[...]}`, `timeout_ms_or_default()`
1_800_000, `env`, `services`); repo roots resolve relative to the manifest root
(default `"."`). `recipes_for_repo_root` uses a matching repo's non-empty recipes
else the top-level fallback; `recipes_for_repo_id`; `is_empty()`. The recipe
subset shipped in P1; the full manifest (protected/live paths, services,
budgets) shipped in P2 via strict `load_workspace_manifest` while
`load_workspace_recipes` remains the lenient P1 view.

`escape-jobs` additions (`crates/escape-jobs/src/service/{watch.rs,metadata.rs,enqueue.rs}`):
`JobService::watch(id) -> Result<JobWatch, JobError>` (`JobWatch::{current,
snapshot, changed}` follows `Merged { target_id }` chains, cycle-capped;
`changed()` returns `None` when the entry disappeared with no newer snapshot),
`set_metadata(id, Value) -> Job` (follows merged target, updates
`job.metadata`, emits `events.changed` persisted by the host bridge and
survives restore), and `enqueue_with_metadata(lane, NewJob, Value) ->
EnqueueResult` (atomically attaches metadata at insert). Tests
`crates/escape-jobs/tests/watch_metadata.rs` (`metadata_attach_watch_and_restore`,
`watch_follows_merged_target_and_metadata_follows_target`,
`metadata_value_is_opaque`).

#### 5.3.1 Recipe shape

```rust
// escape-types (shipped P1; exported at crate root)
pub const DEFAULT_RECIPE_TIMEOUT_MS: u64 = 1_800_000;
pub enum RecipeScope { Root, Subtree, Paths(Vec<String>) } // "root" | "subtree" | {"paths":[...]}
pub struct VerificationRecipe {
    pub id: String,
    pub command: String,
    #[serde(skip_serializing_if="Option::is_none")] pub cwd: Option<String>,
    #[serde(default)] pub scope: RecipeScope, // Root default
    #[serde(skip_serializing_if="Option::is_none")] pub timeout_ms: Option<u64>,
    #[serde(skip_serializing_if="Option::is_none")] pub env: Option<BTreeMap<String, String>>,
    #[serde(rename="async", default="default_true")] pub r#async: bool, // always serialized
    #[serde(skip_serializing_if="Option::is_none")] pub services: Option<Vec<String>>,
}
```

Recipes live in `.escape-agent/workspace.json` under `repos[].verification` or
top-level `verification`. The lenient P1 loader accepts `version`,
`repos[].{id,root?,verification}` and top-level `verification` and ignores
unknown full-manifest keys; the strict P2 loader `load_workspace_manifest`
parses and validates the full manifest (Section 6.1).

```jsonc
{
  "version": 1,
  "repos": [
    {
      "id": "escape",
      "root": ".",
      "verification": [
        { "id": "verify-unit", "command": "cargo test -p escape-runtime", "scope": "root",
          "timeoutMs": 1800000, "async": true },
        { "id": "verify-fmt", "command": "cargo fmt --all --check",
          "scope": { "paths": ["crates/**"] } }
      ]
    }
  ]
}
```

#### 5.3.2 Pipeline

Shipped in
`crates/escape-runtime/src/turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`
(re-export `oc_runtime::QueuedVerification`). Public `Runtime` methods:
`verification_snapshot_hash(&Path) -> String` (repo snapshot from the durable
mutation ledger), `has_pending_verification(repo_root, snapshot_hash) -> bool`
(`queued`/`running` rows), `enqueue_verification_recipe(session, repo_root,
&VerificationRecipe, snapshot_hash) -> Result<Option<QueuedVerification>,
RuntimeError>`, `auto_enqueue_verification(session, repo_root, snapshot_hash) ->
Result<Vec<QueuedVerification>, RuntimeError>`.

- Enqueue ensures an active mission, claims `mission_delivery` key
  `verify:{missionID}:{repoRoot}:{snapshotHash}:{recipeID}` (`direction "out"`,
  ref `ver_...`) before enqueue; a false claim returns `Ok(None)` (single job +
  event set, concurrency-safe). Recipe `cwd` and `env` are applied (`env 'K=V'
  ... <command>` prefix); lane = classifier lane or `default`; job is
  `JobKind::Command`, label `verify:<recipe>`, reason `verification recipe
  <id>`, owner/notify session, `notify_on_finish: false`, `tree_rev:
  Some(snapshotHash)` (coalescing), `enqueue_with_metadata` metadata:
  `{"verification":{repoRoot,snapshotHash,scope,paths?,recipeID,id,timeoutMs,command,managed:true}}`.
  Durable `verification.queued` is emitted and the watcher spawned.
- Watcher (`watcher.rs`, registry keyed by verification id) follows
  `JobService::watch(id)`: emits durable `verification.started` once when the job
  starts/runs, and terminal `verification.recorded` with the same `ver_` id.
  Status mapping: job `succeeded` → `passed`; `failed` → `failed` (message
  containing `timed out`/`timeout` → `timeout`; `interrupted by a restart` →
  `cancelled` signature `restart:verification_interrupted`); `cancelled`/`merged`
  → `cancelled`; recipe timeout (`timeoutMs`, enforced by the watcher at the
  deadline, canceling the running job) → `timeout`. Recorded fields include
  `exitCode`, `durationMs`, `failureSignature`
  `{status}:exit={exit|none}:cmd={short command}`, `source: "recipe"`, captured
  repo/snapshot/scope/paths/recipeID/jobID and the original recipe command.
- A stale snapshot never recomputes evidence: the record stays on the captured
  snapshot and newer unverified edits remain.
- `verify_on_stop` (`turn/run/after.rs`): per blocker, a pending verification
  (`has_pending_verification`) suppresses the nudge; otherwise
  `auto_enqueue_verification` runs configured `async: true` recipes and a newly
  queued run suppresses the nudge; sync recipes (`async: false`) do not
  auto-enqueue and keep the existing nudge-cap path. Failed same-snapshot
  evidence keeps its delivery claim. Foreground tool/job recording skips
  `managed: true` metadata to avoid double-recording.
- Restart: `recover/boot.rs` calls `reattach_verification_watchers` after
  `reconcile_verification_records` and before mission rehydrate; it scans
  `queued`/`running` rows, skips missing job/`job_id: None` and terminal rows,
  rebuilds the watch spec from row fields + job metadata fallbacks (command,
  timeout, scope, recipe), sets `started_emitted = row.status == "running"` and
  dedupes via the watcher registry; C1b's `recover/verify.rs` still terminalizes
  interrupted running rows.
- Residual: if enqueue fails after the delivery claim, the claim remains
  consumed (no unclaim API); `JobState::Timeout` does not exist — timeout is
  watcher-enforced.

**Tests (P1 async — shipped).** `escape-config/tests/workspace_recipes.rs`
(`jsonc_manifest_parses_recipes_with_defaults_and_scopes`,
`top_level_verification_applies_to_manifest_root_and_ancestors_are_searched`,
`absent_manifest_returns_empty_defaults`,
`validation_rejects_duplicate_ids_and_empty_commands`,
`absolute_repo_roots_are_preserved`); `tests/runtime/verify_async_pipeline.rs`
(`enqueue_emits_queued_started_recorded_and_maps_success`,
`duplicate_enqueue_is_idempotent_and_per_recipe_keys_coalesce`,
`failed_and_cancelled_jobs_map_to_terminal_statuses`,
`recipe_timeout_cancels_job_and_records_timeout`), `verify_async_snapshot.rs`
(`stale_snapshot_records_its_own_evidence_only`), `verify_async_recipes.rs`
(`auto_enqueues_recipe_and_suppresses_nudge`,
`pending_verification_suppresses_nudge_on_next_turn`,
`per_repo_recipe_routing_enqueues_each_repo_recipe`,
`sync_recipe_does_not_auto_enqueue_and_nudge_cap_applies`),
`verify_async_restart.rs`
(`restart_reattaches_queued_verification_and_records_once`); plus
`escape-jobs/tests/watch_metadata.rs` above.

### 5.4 Context, step and provider continuity

#### 5.4.1 Mission-aware step budget

**Shipped (Wave C, `9970e89`).** Base `step_budget.*` policy
(`extension_steps`/`max_extensions`/`min_cap`/`thrash_limit`/`window`/
`ceiling_factor`) and durable `session.execution.step_extended` replay stay
unchanged. A runtime-local durable payload
`session.execution.mission_step_extended` (`SessionExecutionMissionStepExtended`
in `turn/budget/mission.rs`, v1 `{sessionID, missionID, steps, totalSteps,
grantIndex, reason}`) is emitted from `turn/run/request.rs` only when base
`evaluate_with_policy` denies, the cap is at least `policy.min_cap`, and the
active mission has at least one non-terminal plan node
(`pending|ready|in_progress|blocked`). `budget::evaluate_mission_extension`
enforces `mission_grants < mission.budget.maxAutoExtensions` (missing/malformed
fallback 2; `0` disables), optional `maxSteps` (deny at cap, clamp grant to
remaining), `tool_calls > 0`, no thrash (thrash never extends), and recent
success; reason `"mission plan progress"`; `grantIndex = base_grants +
recorded_mission_grants + 1`. Replay (`turn/step_grants.rs`) reads both kinds
from the open execution window, accepts mission grants only for the active
mission id up to `maxAutoExtensions` and cumulative cap `<= maxSteps`, and drops
anything else fail-closed; a restart reuses recorded mission grants without
double-granting.

Hard cap (`turn/settle.rs`): on the first `StepLimited`, after durable
`session.execution.step_limit`, `write_checkpoint(session, "step_limit",
Some(cap))` is written best-effort (step-limited turns skip the `turn.settle`
checkpoint; goal sync still runs). When a jobs service is attached and an active
mission exists, the runtime counts `continue:{mission_id}:` deliveries capped at
`MAX_MISSION_STEP_LIMIT_CONTINUES = 3`, claims `mission_delivery` key
`continue:{mission_id}:{checkpoint_id}` (`direction "out"`, ref checkpoint id)
and enqueues `JobKind::Prompt` label `runtime:mission_resume` (same label as
boot recovery so `has_live_wakeup` suppresses a duplicate `resume:` after
restart), reason `Mission step-limit continuation ({key})`, delay 1500 ms,
owner/notify session, with a mission/objective/open-node prompt. Without jobs or
at the cap the turn yields visibly via the durable qualifier + checkpoint.

#### 5.4.2 Compaction preserves typed mission state

**Shipped (Wave C, `9970e89`).** `turn/compaction/mission_state.rs` builds a
bounded `missionState` object from the durable ledger (optional fields omitted,
never `null`): `schemaVersion`, `missionID?`, `objective?`, compact `goal?`
(id/objective/criteria/status), `constraints` (≤50), `plan {nodes ≤100,
currentNodeID?, truncated?}`, `capabilityProfile {version, grants from
effective_capability_profile, protectedPaths?, delegations ≤20}`, `budget
{stepsUsed, stepCap, stepsRemaining, extensionsRemaining,
baseExtensionsRemaining, maxAutoExtensions, maxSteps?}`, `repos ≤20`
(repoRoot/snapshotHash/dirtyFiles/unverifiedFiles/failedVerifications, files
≤50), `checkpoints ≤5`, `activeWaits ≤20`, `activeChildren? ≤20`, `openJobs?
≤20`, `inboxWatermark?`, `outboxWatermark?`.

`turn/compaction/execute.rs` writes a best-effort pre-compaction checkpoint
(trigger `compaction`) before the running row, builds and stores `missionState`
on the running and completed compaction rows, and passes
`<mission-state>{json}</mission-state>` via
`compaction_summary_instruction_with_mission_state` after the existing
preservation guidance and box index. After `session.compaction.ended` it writes
a post-compaction checkpoint trigger `compaction`; the failure/cancel path writes
only the pre checkpoint and preserves exactly one
`session.compaction.started -> ended|failed` pair with the authoritative
`trigger`. Completed-row `instructions = None` invalidation plus
`refresh_turn_instructions` rehydrates the effective profile, tool list and
system prompt from the ledger (not summary prose alone). Stable boxes survive;
temporary boxes expire as today.

#### 5.4.3 Provider 429/503 durable retry (same model)

**Shipped (Wave C, `4821bab`).** **No model fallback**; in-step same-model
multi-key `KeyPool` rotation is unchanged. `MAX_TURN_AUTO_RETRIES = 4` and
backoff `[10_000, 25_000, 60_000, 120_000]` ms are preserved; explicit
`Retry-After` is honored via structured `retryAfterMs` (clamped 2 s..180 s) and
`turn/stream/retry.rs::restore_retry_after_hint` preserves the hint through
`classify_llm_error` (`LlmError::Http { status, body, retry_after_ms }`).

Retry jobs are `JobKind::Prompt` label `runtime:auto_retry`, enqueued with
`JobService::enqueue_with_metadata` metadata
`{"retry":{attempt,maxAttempts,scheduledAt,atMs,delayMs,sessionID,assistantMessageID,message,error,idempotencyKey,model?,missionID?}}`.
`model` records the failed step's resolved `ModelRef` (provider/id/variant/
credentialID, session model fallback) so the explicit model and credential stay
observable across restart; turn resolution itself is unchanged and never uses
`models.chain`. The delivery claim key is
`retry:{session_id}:{attempt}:{assistant_message_id}` (`direction "out"`, ref =
failed assistant msg id, mission = active root mission else
`ensure_active_mission`) and is claimed **before** enqueue; a false claim with a
live retry job adopts the existing job, and stale live retry jobs for the
session are cancelled first. After enqueue/cancel the runtime synchronously
persists the job snapshot via `Store::save_job` so kill -9 cannot lose
Scheduled/Cancelled state.

Boot (`recover/boot.rs`) calls `restore_pending_retries` after verification
reconcile/reattach and before mission rehydration. It scans `jobs.jobs(None,
true)` for `runtime:auto_retry` Prompt jobs, rehydrates `PendingRetry` from
metadata (legacy `Auto-retry #N` reason fallback), skips and cancels consumed
jobs whose deterministic wakeup `msg_{job_id}_{run}` exists in transcript or
inbox, keeps the highest attempt (cancelling older duplicates) and cleans
terminal/missing entries; cancellations are sync-persisted. Restored state feeds
`has_pending_retry`, the retry view, roster, cancellation and attempt
escalation. Step progress clears the pending retry; interrupt cancels the
restored job with a synced Cancelled snapshot.

Residuals: production host terminal persistence for prompt jobs remains async;
the runtime sync-persists Scheduled/Cancelled and restore cleans consumed jobs.
A kill -9 in the tiny window after a prompt job fires but before the synthetic
inbox row commits can refire the wakeup on boot (at-least-once; deterministic
`msg_{job}_{run}` ids prevent duplicate transcript rows). Restored terminal/
cancelled retry jobs do not rewrite idleReason `retry` (existing boot behavior).

**Tests (P1 continuity — shipped).** `tests/runtime/turn_core/mission_budget.rs`
(`mission_extension_extends_mid_plan_on_progress`,
`mission_extension_clamps_to_max_steps`,
`mission_extension_does_not_override_thrashing_with_open_plan`,
`restarted_turn_replays_mission_grants_without_double_grant`),
`mission_budget_resume.rs`
(`hard_cap_checkpoint_schedules_idempotent_continuation_and_resumes`,
`step_limit_continuation_is_bounded_and_yields_visibly_at_the_cap`),
`mission_compaction.rs`
(`compaction_preserves_typed_mission_state_and_rehydrates_profile`);
`tests/runtime/reliability/durable_retry.rs`
(`restart_mid_backoff_resumes_same_model_without_duplicate`,
`consumed_restored_retry_job_is_cleaned_up_without_rehydration`),
`durable_retry_restart.rs`
(`restart_preserves_attempt_count_and_backoff_escalation`,
`interrupt_cancels_restored_pending_retry`), `durable_retry_progress.rs`
(`progress_clears_retry_streak_and_next_failure_starts_at_attempt_one`),
`durable_retry_backoff.rs`
(`explicit_retry_after_is_honored_and_resumes_same_model`,
`backoff_schedule_and_max_attempts_are_preserved`); existing
`reliability/retry.rs`, `reliability/subagent_retry.rs`, `turn_budget`,
`step_limits`, `step_grants`, `manual_compact` and `context_boxes::compaction`
suites remain green.

## 6. P2 — Manifest, Safe deploy, Session Audit, fault suite

**Status: shipped in Wave D (commits `ea74265` foundation, `d81fa37` UI panel,
`99d5257` manifest integration, `94a1b95` Safe deploy, `5f7360a` Session Audit
API, `2a36eec` fault suite/replay).** Source and tests are normative; this
section records the shipped contracts.

### 6.1 Workspace manifest

Shipped in D0 (`ea74265`) and D1 (`99d5257`). The canonical optional file is
`.escape-agent/workspace.json` (JSON/JSONC via `oc_config::parse_jsonc`),
discovered at the session/project start directory or nearest ancestor. When
absent, defaults apply and nothing changes (safe empty policy, `present:false`,
root = normalized start directory).

Types and loader (`crates/escape-config/src/workspace_manifest.rs`, discovery and
shared validation in `crates/escape-config/src/workspace.rs`, root-exported):
`WorkspaceManifest`, `WorkspaceRepo`, `WorkspaceService`, `ServiceHealth`,
`ServiceHooks`, `WorkspaceBudgets`, constants `DEFAULT_HEALTH_TIMEOUT_MS = 5000`
and `DEFAULT_HEALTH_RETRIES = 5`, loader
`load_workspace_manifest(start) -> Result<WorkspaceManifest, WorkspaceError>`,
and the legacy lenient `load_workspace_recipes` view (P1 tests and shapes keep
passing). `WorkspaceError::{Io,Validation}` displays as
`failed to read workspace manifest: ...` / `invalid workspace manifest: ...`.

```jsonc
{
  // optional when absent (accepted as 1); when present must be 1
  "version": 1,
  "repos": [
    {
      "id": "escape",
      "root": ".",                       // relative to manifest root or absolute inside it
      "languages": ["rust"],
      "verification": [
        { "id": "verify-unit", "command": "cargo test --workspace", "scope": "root" }
      ],
      "protectedPaths": ["docs/secrets/**"],
      "services": ["api"]
    },
    {
      "id": "web",
      "root": "web",
      "verification": [
        { "id": "web-build", "command": "bun run build", "cwd": "web" }
      ],
      "protectedPaths": ["secrets/**"]
    }
  ],
  "protectedPaths": ["**/*.pem"],
  "livePaths": [
    "var/lib/escape/escape.sqlite",
    "var/lib/escape/escape.sqlite-wal",
    "var/lib/escape/escape.sqlite-shm",
    "web/dist/**"
  ],
  "services": [
    {
      "id": "api",
      "repoID": "escape",
      "livePath": "var/lib/escape",
      "artifactPath": "target/release/escape",
      "health": {
        "command": "curl -fsS http://127.0.0.1:4096/api/info",
        "url": "http://127.0.0.1:4096/api/info",   // command and/or url (at least one)
        "timeoutMs": 5000,
        "retries": 5
      },
      "restart": { "stop": "systemctl stop escape", "start": "systemctl start escape" },
      "stop": "systemctl stop escape",             // legacy/flat aliases; restart.* wins per field
      "start": "systemctl start escape"
    }
  ],
  "budgets": {
    "diskMinFreeGb": 5,
    "ramMinFreeMb": 512,
    "maxParallelHeavyJobs": 2,
    "maxParallelCargoTargets": 1,
    "targetDir": "target"
  }
}
```

Field summary:

| Field | Meaning |
|---|---|
| `version` | Optional; absent accepted as `1`, present must be `1`. |
| `repos[].{id,root,languages?,verification,protectedPaths?,services?}` | Unique non-empty `id`; `root` default `"."` resolves to an absolute path inside the workspace root; `verification` holds recipes (§5.3); `services` are service ids; repo `protectedPaths` are prefixed by the repo root relative path for matching. |
| `protectedPaths` (top-level + per repo) | Globs protected from ordinary side-effect tools; feed PDP and audit. |
| `livePaths` | Globs for live service databases/artifacts/web dist that only a deploy job may modify. |
| `services[].{id,repoID,livePath,artifactPath?,health?,restart?,stop?,start?}` | Unique non-empty `id`; `repoID` must name a repo; `livePath`/`artifactPath` stay inside the workspace root; `health` requires at least one non-empty `command` or `url` and rejects empty values; `restart.{stop,start}` wins field-wise over top-level `stop`/`start` (`effective_hooks()`); hooks must be non-empty when present. |
| `budgets.{diskMinFreeGb?,ramMinFreeMb?,maxParallelHeavyJobs?,maxParallelCargoTargets?,targetDir?}` | Preflight/concurrency budgets; binary GiB/MiB; `targetDir` must resolve inside the workspace root. |

Validation (strict `load_workspace_manifest`): version when present must be 1;
unique non-empty repo ids and service ids; unique non-empty recipe ids per
array with non-empty command; `repo.services`, `service.repoID` and
`recipes[].services` references must resolve; repo roots, service
`livePath`/`artifactPath` and `budgets.targetDir` must stay inside the workspace
root (lexical normalization plus canonical symlink containment, rejecting `..`
escapes/absolute outside paths); globs must be non-empty, contain no NUL and no
`..` path segment, and have balanced brackets (nested `[` / unmatched `]`
rejected); malformed JSONC/schema is `WorkspaceError::Validation`. Unknown
fields are ignored. The schema has no `depends_on` / dependency graph field, so
there is no cycle claim or cycle validation. `load_workspace_recipes` stays
intentionally lenient for P1 recipe-only shapes (for example dangling recipe
services or roots outside the manifest root pass in that view).

`WorkspaceManifest` helpers (root-exported): `present()`, `manifest_root()`,
`resolve_workspace_path`, `repo(id)`, `service(id)`, `resolve_repo_root(id)`,
`repo_for_path(path)` (longest root prefix), `effective_service_hooks(id)`,
`effective_recipes_for_repo(id)` (repo recipes when non-empty else top-level),
`resolve_service_live_path(service)`. Its `Serialize` emits the HTTP summary
envelope directly.

HTTP: `GET /api/workspace` (protected; `crates/escape-server/src/data/workspace.rs`)
loads from `AppState::directory()`. `200` summary envelope:
`{present, manifestPath?, root, version:1, repos:[...], verification?,
protectedPaths:[...], livePaths:[...], services:[...], budgets:{...}}` with
optional fields omitted (never `null`; `verification` only when non-empty;
repo `root` is the resolved absolute path; service `livePath`/`artifactPath`
remain declared strings and `budgets.targetDir` stays a declared string).
Absent manifest -> `200 {"present":false,"root":"<normalized start>","version":1,
"repos":[],"protectedPaths":[],"livePaths":[],"services":[],"budgets":{}}`.
Invalid manifest -> `500` `{_tag:"WorkspaceManifestError", message:"invalid
workspace manifest: ..."}` (IO/parse/validation message from the loader).
Auth-enabled servers answer `401 UnauthorizedError` first. The route reads the
loader per request (no cache); runtime profile computation reads it per
profile computation.

PDP integration (`crates/escape-runtime/src/capability/manifest.rs`
`WorkspaceManifestPolicy`, wired from session `/location/directory` in
`capability/profile.rs::workspace_policy_for_session`): a present manifest
supplies `livePaths` + each service `livePath` (and `livePath/**`), top-level
`protectedPaths`, repo `protectedPaths` prefixed relative to the manifest root,
default DB sidecar patterns `*.db`, `*.db-wal`, `*.db-shm`, and configured
service ids. An invalid manifest logs a warning and uses an empty policy
(fail-open for tool authorization; `GET /api/workspace` still returns 500).
Matching normalizes/canonicalizes paths against the tool directory and anchors
globs at the manifest root. Side-effect intents (`fs.write`, `process.exec` from
parsed shell/job commands, write/edit/patch/`symbol_edit` paths) that touch a
live/protected/DB path deny with `reasonCode: "live_path_protected"`,
`source: "manifest_live_path"`, action/resource/tool, alternative
`{kind:"tool", tool:"job", description:"Use Safe deploy (job deploy)."}`,
message suffix `[reason_code=live_path_protected; ...]`, `metadata.policy`, one
durable `policy.denied` event and `policy_denied` audit row. Read-only core
(`fs.read`, `fs.search`, `git.read`, `verify`, `delegate`) stays allowed even on
protected/live paths; ordinary reads stay allowed. Mission-profile
`protectedPaths` keep their existing `capability_not_in_profile` /
`capability_profile` denial. Subagents inherit the manifest policy from the
same session workspace root.

Deploy gate: `job` action `deploy` is allowed iff the mission profile grants
`deploy` AND the manifest configures at least one service; missing grant or no
manifest service denies `capability_not_in_profile` (`source:
"capability_profile"`, delegate-organizer alternative; message names the
workspace manifest service). This preserves the P1 `DeployUnavailable` mapping.

Budgets/preflight (`crates/escape-jobs/src/budget.rs`, root-exported):
`ResourceAvailability {diskFreeBytes?, ramAvailableBytes?}`, `trait
ResourceProbe`, `SystemResourceProbe` (`/proc/meminfo` `MemAvailable` +
`df -Pk` via safe `std::process` with bounded 2 s timeout; parse/timeout
failures yield `None`), `check_budgets`, `budgets_configured`, `is_heavy_lane`
(`cargo`, `cargo:*`, `heavy`), `is_cargo_lane`, `active_target_dirs` (manifest
`targetDir` plus `CARGO_TARGET_DIR`), `probe_path`, `GIB_BYTES`/`MIB_BYTES`.
`JobService` exposes `set_budgets`, `with_budgets`, `budgets`,
`set_resource_probe`, `with_resource_probe`, `target_dir`,
`active_target_dirs`, `preflight_budgets(lane, kind)` and
`preflight_budgets_with(&budgets, lane, kind)`. `JobError::BudgetExceeded
{resource, required, available}` (`resource` is `"disk"|"ram"|
"maxParallelHeavyJobs"|"maxParallelCargoTargets"`; disk/RAM values are bytes
after GiB/MiB conversion; concurrency `required = active + 1`, `available =
cap`; Display `job budget exceeded for \`{resource}\`: requires {required},
available {available}`). Preflight runs before insert for heavy/cargo `Command`
jobs in `enqueue_inner` and for deploy route/tool/runner; resource checks cover
heavy/cargo lanes and non-`Command` kinds, concurrency caps count active
`Queued|Running` `Command` jobs on heavy/cargo lanes (held/scheduled/
waiting-dep/coalesced subscribers and deploy jobs are not counted). An unknown
probe sample skips only that resource check. `POST /api/job` and the deploy
route map `BudgetExceeded` to `409 ConflictError` with extras
`resource`/`required`/`available` and message
`Job budget exceeded for \`{resource}\`: requires {required}, available
{available}`; nothing is enqueued on refusal. CLI bootstrap
(`oc-cli/src/bootstrap/runtime.rs::attach_extensions`) attaches manifest
budgets to `JobService` when configured. Recipe repo scoping uses
`load_workspace_manifest`/`effective_recipes_for_repo`; the P1 async pipeline
keeps routing to the repo recipes per repo root.

Audit integration: `escape-runtime/src/audit/resources.rs` discovers the manifest
from the session directory (invalid manifest logs warn and falls back to
default budgets), probes disk/RAM at resolved `targetDir` when it exists else
manifest root/session dir, and reports `activeTargetDirs` from
`oc_jobs::active_target_dirs`.

**Tests (manifest/PDP/budgets).** `escape-config/tests/workspace_manifest.rs`
(`full_manifest_parses_jsonc_and_resolves_paths`,
`manifest_serializes_as_summary_envelope_with_optional_omission`,
`absent_manifest_returns_defaults_and_empty_summary_envelope`,
`manifest_is_discovered_from_nested_ancestor_and_accepts_p1_recipe_only_shape`),
`workspace_manifest_hooks.rs` (`service_hooks_accept_restart_flat_shape_and_field_fallbacks`,
`restart_and_flat_hooks_parse_from_manifest_and_effective_hooks_normalize`,
`health_defaults_and_optional_fields`,
`workspace_manifest_default_is_empty_present_false`),
`workspace_manifest_paths.rs`
(`repo_paths_live_artifact_and_target_must_stay_inside_workspace_root`,
`symlink_escape_is_rejected_canonically`, `invalid_globs_are_rejected`,
`health_and_hooks_reject_empty_values`,
`malformed_jsonc_is_a_validation_error`,
`p1_recipe_loader_remains_lenient_for_p1_only_shapes`),
`workspace_manifest_validation.rs` (`version_must_be_one_when_present`,
`duplicate_ids_are_rejected`,
`dangling_repo_and_service_references_are_rejected`);
`escape-runtime/tests/runtime/capability_manifest.rs`
(`manifest_live_and_protected_paths_deny_write_edit_and_allow_read`,
`manifest_live_paths_deny_shell_job_protected_and_db_sidecars`),
`capability_deploy_gate.rs` (`deploy_denied_without_manifest_service`,
`deploy_allowed_with_manifest_service_and_grant_then_denied_when_grant_removed`,
`mission_profile_protected_paths_keep_capability_not_in_profile`),
`verify_async_repo_manifest.rs`
(`workspace_root_manifest_repo_verification_routes_by_repo_root`);
`escape-jobs/tests/budget.rs` (`low_disk_and_ram_refuse_before_enqueue`,
`heavy_and_cargo_caps_count_queued_and_running_jobs`,
`preflight_method_checks_resources_for_deploy_style_jobs_and_target_dir`);
`escape-server/tests/http/workspace_routes.rs` (absent/present/invalid/auth),
`workspace_budget.rs` (`job_budget_exceeded_maps_to_409_and_enqueues_nothing`).

### 6.2 Safe deploy `JobKind::Deploy`

Shipped in D2 (`94a1b95`). `JobKind::Deploy` serializes as `"deploy"`; all
exhaustive matches (dispatch, timer, enqueue, control/merge/split/coalesce,
notify, server job, CLI events) include it. Deploy jobs run on lane `"deploy"`,
may be scheduled/depended/cancelled/held/released, never merge/split/coalesce,
and terminal deploy events notify via `notify_on_finish` without emitting
compat `lane.*` events.

#### 6.2.1 Job kind, tool and HTTP

- Tool: `job` action `"deploy"` (`escape-runtime/src/job/tool/deploy.rs`, schema in
  `job/tool/schema.rs`) with fields `serviceID` (required), `repoID?`,
  `recipeID?`, `artifactPath?`, `targetPath?`, `version?`, `dryRun?`,
  `sessionID?` (camelCase primary, snake_case aliases accepted); session must be
  in the caller's tree; defaults `sessionID` to caller; validates version,
  manifest/plan, budget preflight, ensures the executor with the runtime
  store/sink, enqueues a held job, persists `deploy_run(pending)` synchronously,
  releases, and returns `{job, subscribed:true}`. PDP gates the action.
- HTTP: protected `POST /api/job/deploy` (`escape-server/src/data/job_deploy.rs`)
  body:
  `{serviceID, repoID?, recipeID?, artifactPath?, targetPath?, version?, dryRun?, sessionID?}`
  with optional `?sessionID=` query (query wins over body; trimmed/empty
  ignored). Order of checks: query/body parse -> `400 SchemaError`; jobs/store
  attached -> `503 ServiceUnavailableError`; unknown `sessionID` ->
  `404 SessionNotFoundError` (`sessionID` extra); invalid `version` -> `409
  ConflictError`; manifest loaded from the session directory when it loads and
  is present, otherwise from the server directory -> invalid server manifest
  `500 WorkspaceManifestError` (an invalid session manifest falls through to
  the server directory; absent both surfaces as `409 ConflictError` "workspace
  manifest is not configured" at plan resolution); plan resolution ->
  `404 ServiceNotFoundError` (`serviceID`) / `404 RepoNotFoundError` (`repoID`)
  / `409 ConflictError` for invalid/unconfigured/missing livePath/unknown
  recipe/DB target/version/artifact or target containment; budget preflight ->
  `409 ConflictError` (`resource`/`required`/`available` extras); enqueue/save/
  release failures -> structured job errors/500. Success is `201 {job,
  subscribed:true}` (the shipped route always creates a new job; there is no
  `200` adopted-existing branch). `POST /api/job` with `kind:"deploy"` answers
  `400 BadRequestError` pointing at `/api/job/deploy`.
- Deploy creates the job held with metadata `{"deploy":{...}}`, persists the
  `deploy_run` row (`phase:"pending"`, `artifact_digest:""`) synchronously
  before releasing; save/release failure cancels the job.

#### 6.2.2 Phases and execution

```
pending -> staging -> staged -> swapping -> restarting? -> verifying -> succeeded
               |          |           |            |             |
               v          v           v            v             v
             failed    failed    rolling_back <- rolling_back  rolling_back
                                  -> rolled_back (job failed)
                                  -> rollback_failed (critical error)
```

Dry run: `pending -> staging -> staged -> verifying -> succeeded`; post-deploy
verification recipes run in the staged repo (when recipe-built) else the repo
root; no swap, restart hooks or health gate; live is untouched; a verifying
failure emits `rolling_back -> rolled_back` (no filesystem restore) and fails
the job. `DeployPhase` (`escape-types::deploy`, root-exported) has 11 variants
`pending, staging, staged, swapping, restarting, verifying, succeeded, failed,
rolling_back, rolled_back, rollback_failed` (snake_case wire; `as_str`,
`FromStr`, `is_terminal`, `is_open`, `ALL`, `OPEN` = 7 non-terminal phases).

| Phase | Shipped action |
|---|---|
| `pending` | Job accepted; strict manifest/plan preflight; pending budget re-check via `check_budgets` with `SystemResourceProbe` and manifest budgets (`fail_phase` on refusal). |
| `staging` | Build/copy into `<workspace>/.escape-agent/deploy-staging/<job_id>`. With `recipeID`: copy repo excluding `.git`, `target`, manifest live/protected paths, `.escape-agent/deploy-staging`, DB sidecars, manifest `targetDir`, and absolute/escaping symlinks; run recipe in staged copy (cwd/env/timeout); locate `artifactPath` relative to staged repo. Without a recipe: copy resolved artifact file/dir (symlink containment, DB sidecars excluded) into staging. Live untouched. |
| `staged` | Version re-validated (`[A-Za-z0-9._+-]{1,128}`), artifact must exist/non-empty (empty file rejected), no symlink artifact, no escaping tree; `sha256` raw lowercase hex digest (64 chars, directory digest folds relative paths/kinds/contents) and size recorded via `Store::update_deploy_phase`; `artifact_digest` persisted with `staged`. |
| `swapping` | Resolve destination (`targetPath` override inside service `livePath` or manifest `livePaths`, default service `livePath`; file into existing dir/target `dest/<artifact filename>`, dir artifact replaces target dir; DB path suffixes `.db`, `.db-wal`, `.db-shm`, `.sqlite`, `.sqlite-wal`, `.sqlite-shm` rejected; directory targets containing DB sidecars refused). Persist `swapping` with `previous_target_path`/`rollback_path`; rename existing destination to sibling `.<name>.deploy-rollback-<job_id>` (fsync parent); fsync staged path; atomic same-filesystem rename into destination; fsync parent. |
| `restarting?` | Only when effective hooks exist: `sh -c` stop then start in workspace root, 60 s timeout each; failure rolls back. |
| `verifying` | Health gate (`command` and/or `url`, `timeoutMs` default 5000, `retries` default 5, bounded backoff `(attempt+1)*50` ms cap 500; command via `sh -c`; HTTP GET with `http://` only and 200..399 success) plus post-deploy verification recipes (effective repo recipes excluding the staging recipe, sequential in repo root); failure rolls back. |
| `succeeded` | Staging cleaned; previous target backup retained for rollback (no automatic backup pruning). |
| `failed` | Pre-swap failure (pending/staging/staged); live untouched; job fails with `deploy failed in <phase>: <reason>`. |
| `rolling_back` | Later-phase failure (swapping/restarting/verifying): best-effort hooks for restarting/verifying failures, then atomic backup restore (or remove newly installed destination when no prior target); failure path retains failing-phase reason. |
| `rolled_back` | Restore succeeded; job fails with `deploy failed in <phase>: <reason>; rolled back`. |
| `rollback_failed` | Restore failed (including injected fault seam); job fails with `deploy failed in <phase>: <reason>; rollback_failed: <critical>`. |

Staging and swap protect live SQLite DB/WAL/SHM: copy/staging excludes sidecars,
plan rejects DB artifact/target paths, directory swaps refuse destinations
containing DB files, and verification/rollback never rewrite sidecar files.

#### 6.2.3 Persistence, events, recovery and wiring

- Migration `0021_deploy_audit` (`crates/escape-store/src/schema/extensions.rs`,
  §7.4) creates `deploy_run`; store repo `crates/escape-store/src/deploy.rs`:
  `DeployRunRow`, `DeployPhaseUpdate`, `save_deploy_run` (validates non-empty
  id/service/repo/artifact/target; upsert), `get_deploy_run`,
  `update_deploy_phase` (phase/error/updated always written; path/digest fields
  only overwrite when `Some`; `None` when missing), `open_deploy_runs` (7 open
  phases ordered `created ASC, id ASC`), `list_deploy_runs` (newest first,
  optional service filter, default 50 cap 500). `DeployRunRow`/`DeployPhaseUpdate`
  are root-exported.
- Every transition persists `deploy_run` synchronously (`Store::update_deploy_phase`)
  before notifying: ledger-only `mission_event` kind `deploy.phase`
  (`DeployPhasePayload`, `durable=false` v1, appended when `sessionID` resolves
  to a session node and active mission; skipped otherwise) and ephemeral SSE
  `job.deploy.phase` v1 `{jobID, serviceID, phase, error?}` (error omitted on
  success; payload type for the typed payload struct is `deploy.phase`,
  `DURABLE=false` v1, while the bus event kind is `job.deploy.phase`). No
  session-log durable `deploy.phase` event is emitted.
- Boot recovery: `escape-runtime/src/recover/boot.rs` calls `recover_deploy_runs`
  after verification reattach/retry restore and before mission rehydration;
  `recover_deploy_runs(store, sink, jobs)` reads open rows: `pending/staging/
  staged` -> `failed` (staging cleaned; live untouched); `swapping/restarting/
  verifying/rolling_back` -> `rolling_back` then restore backup (or remove new
  destination without backup; destination derived from `previous_target_path`
  or backup naming) -> `rolled_back` or `rollback_failed`; staging leftovers
  for each processed open row are cleaned when the manifest root is
  discoverable; terminal rows are skipped; second call processes 0 rows
  (idempotent); when `JobService` is available,
  job state/message is synced through `fail_job`. Job/mission rows recover
  before inbox wake; `JobService::restore` marks an interrupted running deploy
  job failed and runtime recovery updates its message.
- Runner seam: `escape-jobs::DeployRunner` trait (`run` +
  `run_cancellable(CancellationToken)`), `JobService::{set_deploy_runner,
  with_deploy_runner, has_deploy_runner}`, missing runner fails the job with
  `deploy runner is not configured for job ...`. `escape-runtime::job::deploy`
  split modules (`{mod,plan,resolve,paths,stage,copy,process,health,verify,
  swap,events,recover,actions,engine,live,setup}.rs`) export `DeployRequest`,
  `DeployPlan`, `DeployPlanError`, `DeployExecutor::{new,without_sink,
  with_resource_probe,with_rollback_failure}`, `ensure_deploy_executor`,
  `recover_deploy_runs`, `mark_deploy_run`, `validate_version`, re-export
  `DeployPhase`. `ensure_deploy_executor` is called lazily by the HTTP route and
  job tool, and at CLI bootstrap (`attach_extensions`) with `BusSink`; CLI
  terminal notification delivers `<job-completed>` to the notify session and
  skips compat `lane.*` events for deploy.
- Budget preflight uses manifest budgets when configured else `JobService`
  budgets; deploy route/tool call `preflight_budgets_with(..., "deploy",
  JobKind::Deploy)`, executor re-checks budgets in `pending` with its probe.
- Error tags: `404 ServiceNotFoundError` (`serviceID`), `404 RepoNotFoundError`
  (`repoID`), `404 SessionNotFoundError` (`sessionID`), `409 ConflictError`
  (invalid/unconfigured/recipe/version/DB/target/budget), `500
  WorkspaceManifestError` (invalid manifest), `503 ServiceUnavailableError`
  (jobs/store/runtime missing), `401 UnauthorizedError` (auth). Redeploy
  destination semantics: existing dir + file artifact -> `dest/<artifact
  filename>`; dir artifact -> target dir; symlink target cannot be replaced by
  a directory; backup path `.<name>.deploy-rollback-<job>`.

**Tests (deploy).** `escape-jobs/tests/deploy.rs` (`deploy_kind_serializes_as_deploy`,
`deploy_dispatches_registered_runner_persists_and_notifies`,
`missing_deploy_runner_fails_job_with_structured_message`,
`deploy_cancel_before_dispatch_and_held_state`,
`deploy_timer_fires_and_dependency_promotes`,
`deploy_jobs_never_merge_split_or_coalesce`,
`restore_preserves_deploy_kind_and_fails_interrupted_running`);
`escape-store/tests/store/deploy_run.rs`
(`save_get_update_round_trip_and_optional_fields`,
`save_upsert_replaces_existing_row_and_update_missing_is_none`,
`open_deploy_runs_filters_terminal_phases_and_orders_by_created`,
`list_deploy_runs_orders_newest_first_filters_service_and_caps`,
`deploy_rows_persist_across_store_reopen`,
`save_rejects_empty_required_fields`); `deploy_run_migrations.rs`
(`fresh_database_applies_0021_deploy_audit`,
`database_at_0020_upgrades_to_0021_preserving_audit_checksums_and_rows`);
`escape-runtime/tests/runtime/deploy.rs`
(`copy_file_deploy_swaps_backup_and_emits_phases`,
`copy_directory_deploy_replaces_tree_with_backup`,
`recipe_deploy_copies_excludes_runs_hooks_and_verifies`,
`dry_run_stages_verifies_without_swapping_live`,
`health_url_gate_passes_against_local_listener`,
`recovery_cleans_leftover_staging_for_terminal_rows`), `deploy_faults.rs`
(`staging_recipe_failure_leaves_live_untouched`,
`staged_validation_rejects_empty_artifact_and_invalid_version`,
`missing_artifact_fails_in_staging`, `health_failure_rolls_back_live_content`,
`hook_start_failure_rolls_back_and_restores_old_target`,
`post_deploy_verification_failure_rolls_back`,
`rollback_failure_surfaces_rollback_failed_critical_error`,
`database_targets_and_artifacts_are_rejected_by_plan`,
`directory_swap_onto_target_containing_database_rolls_back`),
`deploy_crash.rs` (`recovery_fails_pre_swap_phases_and_cleans_staging`,
`recovery_restores_backup_for_post_swap_phases_idempotently`,
`recovery_without_previous_target_removes_new_destination`,
`recovery_marks_rollback_failed_when_restore_fails`,
`stored_phase_update_preserves_optional_fields`,
`runtime_start_runs_deploy_recovery`,
`recovery_syncs_job_service_state_and_message`), `deploy_tool.rs`
(`job_tool_deploy_action_runs_safe_deploy`,
`job_tool_deploy_rejects_unconfigured_manifest`);
`escape-server/tests/http/deploy_routes.rs`
(`deploy_route_returns_201_and_emits_phases_ledger`,
`deploy_route_409_for_unconfigured_invalid_db_and_budget`,
`deploy_route_dry_run_and_fault_scenarios`), `deploy_404.rs`
(`deploy_route_404_for_unknown_service_repo_and_session`), `deploy_auth.rs`
(`deploy_route_is_protected_by_auth`); `oc-cli/src/job/events.rs`
`deploy_terminal_delivers_inbox_and_skips_compat_lane_events`; fault scenario 7
in §6.4.

### 6.3 Session Audit and self-diagnostics

Shipped in D3 API (`5f7360a`) and UI (`d81fa37`).

HTTP: protected `GET /api/session/{sid}/audit?scope=tree|session&since=<epoch_ms>`
(`escape-server/src/data/session/audit.rs`). Defaults: `scope=tree` (empty/absent
also `tree`), no `since`; `scope` accepts `tree` or `session`, `since` is epoch
ms. Validation order: query parse/scope -> `400 SchemaError` (via
`query_error`); missing store -> `503 ServiceUnavailableError`; missing session
-> `404 SessionNotFoundError`; missing runtime -> `503 ServiceUnavailableError`.
Success returns the **bare `SessionAuditReport`** JSON (camelCase, optional
fields omitted, never `null`; deterministic `BTreeMap` ordering); unknown
fields ignored. `scope=tree` resolves the requested session's root
(`session_node.root_id`) and includes the root-resolved subtree/peers up to
`AUDIT_TREE_SESSION_LIMIT = 200` sessions; `scope=session` is just `[sid]`;
`report.sessionID` is the requested id.

```rust
pub struct SessionAuditReport {
    session_id: String,                 // sessionID
    scope: String,                      // "tree" | "session"
    generated: i64,                     // epoch ms
    policy: PolicyAudit,                // denials, byReason, recent (<=20)
    verify: VerifyAudit,                // nudges, loops, unverified[], recent (<=20)
    background: BackgroundAudit,        // requests, noopRequests, detachedWaits, foregroundWaits
    observer: ObserverAudit,            // cancellations, repairs{notify,steer,requeue,checkpoint,cancelTool,restartSubagent,interrupt}, checkpoints
    jobs: JobAudit,                     // queued, running, failed, succeeded, lockWaitMs{total,max,p95}, longestWait?
    usage: UsageAudit,                  // steps{total,perSession,extensions,limitHits}, tokens{input,output,bySession}, context{compactions,peakTokens}
    resources: ResourceAudit,           // diskFreeBytes?, ramAvailableBytes?, activeTargetDirs?
    warnings: Vec<AuditWarning>,        // {code, severity:"warn"|"critical", message, count?}
}
```

Types live in `crates/escape-types/src/audit.rs` (root-exported), including
`AuditThresholds {verifyNudgeLoop:3, policyDenialPattern:3, jobLockWaitMs:60_000}`
with `Default` + `with_*` builders, consts
`DEFAULT_AUDIT_VERIFY_NUDGE_LOOP=3`,
`DEFAULT_AUDIT_POLICY_DENIAL_PATTERN=3`,
`DEFAULT_AUDIT_JOB_LOCK_WAIT_MS=60_000`, `AuditSeverity::Warn|Critical`
(`as_str` -> `"warn"|"critical"`), `AuditWarning::new(...)`, and all section
structs (`PolicyAudit`, `PolicyRecentAudit`, `VerifyAudit`,
`VerificationRecentAudit`, `UnverifiedAudit`, `BackgroundAudit`,
`ObserverAudit`, `ObserverRepairsAudit`, `JobAudit`, `LockWaitAudit`,
`LongestWaitAudit`, `UsageAudit`, `StepsAudit`, `TokensAudit`,
`SessionTokensAudit`, `ContextAudit`, `ResourceAudit`). `PolicyAlternative` is
reused for `recent[].alternative`.

Data sources and bounds (`crates/escape-store/src/audit.rs` +
`src/audit/{verify,jobs,usage}.rs`, `escape-runtime/src/audit/**`; all queries
parameterized and scoped to a bounded session-id set; `since` is `created >=
since` on dated rows; recent lists cap at 20; job/observer/mutation/verification
scans cap at 500 newest; usage scans cap at 500 newest per session/kind):

- `policy`: `policy_denied` rows scoped by `session_id IN scope`; totals and
  `byReason` via `GROUP BY reason_code`; patterns via `GROUP BY reason_code,
  tool` (empty tool normalized to omitted); recent 20 newest
  (`created DESC, id DESC`) with best-effort parsed `alternative_json`
  (invalid alternative ignored); `since` filters `created`.
- `verify`: `verify_nudge` row count + loop count (`count >= threshold`; since
  filters `last_at >= since`); recent 20 `verification_record` newest
  (`duration_ms` negative/absent omitted); **unverified** derived from current
  `mutation_record`/`verification_record` ledger state for repo roots in scope
  (not filtered by `since`), snapshot hash = sha256 over sorted normalized code
  files `(path, content sha256 | "missing")`, covering the same
  `covers`/`subtree|paths` glob rules as `turn/verify/derive.rs`; `files` are
  the unverified files; `failedVerifications` are newest unsuperseded
  failed/timeout records (deduped failure signature/command, max 20, omitted
  when empty). `since` applies only to nudges/recent.
- `background`: `mission_event` scoped by
  `(session_id IN scope OR actor_session_id IN scope OR (session_id/actor empty
  AND mission.root_session_id IN scope))`; `requests` = `wait.background_requested`
  count; `noopRequests` = those with JSON `noop` true/1; `detachedWaits` =
  `wait.detached` count; `foregroundWaits` = `wait.registered` count minus
  distinct `wait.detached` `.wait.id` values (saturating at 0); `since` filters
  `created`.
- `observer`: `observer_repair` rows with `root_id IN scope OR target_id IN
  scope` (newest 500 then `GROUP BY kind`); mapping `notify`, `steer`,
  `requeue|retry_tool` -> requeue, `checkpoint`, `cancel_tool`,
  `restart_subagent`, `interrupt`; other kinds (`compact_context`,
  `switch_model`, `repost`, `request_budget_extension`, unknown) are ignored in
  per-kind counters, while `cancellations` = `cancel_tool + restart_subagent +
  interrupt` plus `compact_context` rows; `checkpoints` =
  `mission_checkpoint` rows scoped by session or mission root; `since` filters
  `time_created`/`created`.
- `jobs`: `job` rows bound by
  `(notify_session_id IN scope OR payload.ownerSession IN scope OR
  payload.sessionID IN scope)` (newest 500). `queued` counts
  `queued|scheduled|waiting_dep|held|pending_restart`; `running`/`failed`/
  `succeeded` are direct; `cancelled`/`merged` ignored. Lock wait =
  `payload.startedMs - COALESCE(payload.queuedMs, job.queued)` for rows with a
  started timestamp (non-negative), `total`/`max`/nearest-rank p95
  (`ceil(0.95*n)-1`, computed `((95*n).div_ceil(100)).max(1)` index-1),
  `longestWait` max positive wait (first tie by queued/id). `since` compares
  `COALESCE(payload.queuedMs, job.queued) >= since`. Caveat: terminal job rows
  are pruned at boot (`delete_terminal_jobs`), so failed/succeeded counts reflect
  retained rows.
- `usage`: durable `event` rows `type = '<kind>.1'` scoped by `aggregate_id IN
  scope`: `session.step.ended` (steps count, input/output tokens, peak
  input+output), `session.execution.mission_step_extended` (extensions),
  `session.execution.step_limit` (limitHits), `session.compaction.ended`
  (compactions); per-session/kind scans capped at newest 500; `since` filters
  `created`.
- `resources`: runtime discovers manifest from session directory (invalid
  manifest logs warn and falls back to default budgets); probe path is resolved
  `budgets.targetDir` when it exists else manifest root/session dir; disk/RAM
  bytes from injectable `ResourceProbe` (`SystemResourceProbe` production);
  `activeTargetDirs` = raw manifest `targetDir` plus `CARGO_TARGET_DIR` when
  set, omitted when empty.
- Runtime API (`crates/escape-runtime/src/audit/{mod,resources,warnings}.rs`):
  `AuditScope {Tree,Session}`, `SessionAuditOptions {scope, since, thresholds,
  generated?}` (defaults = production thresholds/now), `Runtime::
  session_audit_report(session_id, scope, since)` and
  `session_audit_report_with(session_id, &options, &dyn ResourceProbe)`,
  `build_session_audit_report(store, directory, session_id, &options, probe)`,
  re-export `ResourceProbe`/`ResourceAvailability`. Server uses default
  thresholds and `SystemResourceProbe`.

Warnings (`escape-runtime/src/audit/warnings.rs`, deterministic order; all
thresholds configurable through `AuditThresholds` builder, server uses
defaults):

1. `verify_nudge_loop` (`warn`, count=loops) when `loops > 0` (default loop
   threshold 3);
2. `background_noop` (`warn`, count=noopRequests) when `noopRequests > 0`;
3. `observer_cancellations` (`warn`, count=cancellations) when `cancellations >
   0`;
4. `policy_denial_pattern` (`warn`, count=pattern count) one per
   `(reason_code, tool)` pair with count >= threshold (default 3), sorted by
   reason then tool; message names reason and tool when present;
5. `job_lock_wait` (`warn`, no count) when `lockWaitMs.max > threshold` (default
   60_000 ms);
6. `resources_low` (`critical`, no count) one warning per breached manifest
   budget resource (disk first then ram) when sampled bytes <
   `diskMinFreeGb*GiB` / `ramMinFreeMb*MiB`; message includes resource,
   available/required bytes and GiB/MiB;
7. `unverified_changes` (`warn`, count=total files across unverified entries)
   when unverified is non-empty;
8. `step_limit_hits` (`warn`, count=limitHits) when `limitHits > 0`.

UI (`ui/vendor/opencode/packages/app/src/session/audit/`: `audit-wire.ts`,
`audit-format.ts`, `audit-sections.tsx`, `audit-dialog.tsx`, `open.tsx`,
`audit-dialog.css`): reachable from the session timeline header `⋯` menu
(`Session audit…`) and command palette / slash command `session.audit` /
`/audit` (child sessions too). Fetches `GET /api/session/{sid}/audit?scope=tree`
with Basic auth on open and explicit Refresh (aborts/supersedes prior request;
Refresh disabled while loading). States: loading, unavailable (503/405 with
reason), error (404/500/network/malformed with status and Retry), report.
Deterministic section order: warnings banner, policy, verify, background,
observer, jobs, usage, resources; warnings render severity (`warn`/`critical`
with danger styling and `×count`), optional fields omitted, unknown fields and
malformed optional rows dropped, bytes/durations/UTC timestamps formatted
deterministically. No new dependencies or global store; i18n strings added to
`en.ts` (other locales fall back to English). See `docs/13-ui.md`.

**Tests (audit).** `escape-store/tests/store/audit_queries.rs`
(`audit_policy_counts_patterns_recent_since_and_scope`,
`audit_background_counts_noop_detached_and_foreground_waits`,
`audit_observer_maps_repairs_cancellations_and_checkpoints`),
`audit_jobs.rs` (`audit_jobs_states_lock_wait_p95_longest_and_since`,
`audit_jobs_p95_nearest_rank_over_twenty_waits`),
`audit_verify_usage.rs`
(`audit_verify_nudges_recent_unverified_and_failed_verifications`,
`audit_verify_matches_the_repo_wide_ledger_snapshot_hash`,
`audit_usage_aggregates_steps_tokens_extensions_limits_and_compactions`,
`audit_verify_recent_rows_are_bounded_to_twenty`);
`escape-runtime/tests/runtime/audit_warnings.rs`
(`audit_warnings_cover_all_codes_in_deterministic_order`,
`audit_threshold_overrides_and_tree_vs_session_scope`,
`audit_since_filters_sections_and_invalid_manifest_falls_back`);
`escape-types/tests/audit_report.rs`; `escape-server/tests/http/audit_routes.rs`
(`audit_route_returns_report_tree_session_since_and_errors`), `audit_errors.rs`
(`audit_route_without_runtime_is_503_and_auth_is_401`); UI
`src/session/audit/audit.test.ts` (32 tests) and
`test-browser/session-audit.test.ts` (2 tests: menu/report/refresh/close and
404/503/405/network/malformed + Retry).

### 6.4 Fault-injection and replay tests

Shipped in D4 (`2a36eec`). Dedicated offline suite
`crates/escape-server/tests/fault_injection.rs` + 20 split modules under
`crates/escape-server/tests/fault_injection/` (`support.rs`, `runtime_harness.rs`,
`server_harness.rs`, `jobs_support.rs`, `server_jobs.rs`, `observer_support.rs`,
`deploy_fixture.rs`, `replay_seed.rs`, `replay_fold.rs`, and the scenario
modules below), plus fixture
`crates/escape-testkit/fixtures/mission-runtime/incident.jsonl` (59 records) and
`README.md`. All tests are deterministic/offline: temp dirs/SQLite, scripted
model clients, fake command/health hooks, no network or API keys.

| # | Acceptance scenario | Shipped test(s) |
|---|---|---|
| 1 | Session scenario: structured denial/alternative + core tools preserved + live untouched; shell detach returns promptly and completes via inbox; wrapped `flock` verification records passed for repo snapshot; observer notify/steer/checkpoint applied and mission completes | `fault_session_scenario::session_scenario_denial_detach_verify_ladder_completion`, `fault_verification_wrap::wrapped_verification_corpus_records_passed_for_repo_snapshot` |
| 2 | Kill -9 mid-mission: real child process SIGKILL plus reopen; mission/checkpoint/verification/mutation/inbox/queued+retry jobs survive; exactly one recovery continuation per `(mission, checkpoint)`; retries/inbox not duplicated | `fault_restart_child::kill_child_entry`, `fault_restart_mission::sigkill_preserves_mission_ledger_and_recovers_once` |
| 3 | Provider 429/503: in-step rotation same model; durable Retry-After retry survives restart on same model/key with no fallback/duplicate; 503 schedules durable retry | `fault_provider_retry::in_step_multi_key_rotation_stays_on_same_model`, `retry_after_durable_retry_survives_restart_and_resumes_same_model`, `service_unavailable_503_schedules_durable_retry_without_fallback` |
| 4 | Step limit: progress extends to mission cap, hard cap writes checkpoint + one continuation; replay grants no second extension | `fault_step_limit::progress_extends_to_mission_cap_then_hard_cap_continuation`, `replay_grants_no_second_extension` |
| 5 | Compaction: typed state preserved in request/row; exactly one started→ended pair, zero failed, pre/post checkpoints, restricted profile rehydrated | `fault_compaction::compaction_preserves_typed_mission_state_with_one_pair` |
| 6 | Timeout/detach race + observer: detach wins and job survives timeout; silent tool escalates ladder in order; progressing build not cancelled | `fault_timeout_observer::detach_wins_timeout_race_and_job_survives`, `silent_tool_escalates_ladder_in_order`, `fault_observer_progress::progressing_build_is_not_cancelled_by_observer` |
| 7 | Deploy fault: staging/health failures leave live + DB/WAL/SHM untouched; dry-run/DB target rejection; crash after swap recovers rolled back idempotently | `fault_deploy::staging_and_health_failures_leave_live_and_db_sidecars_untouched`, `dry_run_and_db_target_rejection`, `crash_after_swap_recovers_rolled_back_idempotently` |
| 8 | Incident replay: fixture seeded into temp SQLite, real audit builder + fold; 0 capability loss/all denials alternatives, 0 effective no-op detach after dedupe, progressing tools not cancelled; deterministic repeated replay | `fault_replay_fixture::incident_fixture_replay_zero_capability_loss_and_deterministic` |

(17 tests total, all passing in `cargo test -p escape-server --test fault_injection
-- --test-threads=1`.)

Fixture (`incident.jsonl`, 59 JSONL records with a `record` discriminator;
provenance documented in `crates/escape-testkit/fixtures/mission-runtime/README.md`):
the raw 16-hour/52-session transcript is not available in the repository, so
the fixture is a **constructed, schema-faithful, anonymized** sample of that
incident shape (ids `ses_fixture_*`, `msg_fixture_*`, `evt_fixture_*`,
`ver_fixture_*`, `rep_fixture_*`, `wait_fixture_*`, `call_fixture_*`, path
`/anon/workspace`). Counts: 4 sessions (root + 3 workers), 1 message, 2 tool
inventories (listing all primary core tools `read`, `glob`, `grep`,
`code_intel`, `code_map`, `shell`, `job`, `lane`), 25 policy denials (10
`live_path_protected/write`, 10 `capability_not_in_profile/write`, 4
`complex_side_effect_denied/edit`, 1 `protected_artifact/write`; all carry
structured alternatives), 3 `wait_registered`, 2 `wait_detached`, 5
`background_request` (2 effective `noop:false` + 3 duplicate `noop:true`), 5
`verify_nudge` rows (one loop count 3), 3 wrapped passed verification records
(`flock`, `timeout` + `bash -lc`, `xargs`), 6 `observer_repair` rows (2 notify,
1 steer, 1 checkpoint, 2 cancel_tool on silent calls), 3 progressing tool
observations (none cancelled). Replay fold (`replay_fold.rs`) asserts 0
capability-loss findings, 0 denials without alternative, 0 effective no-op
detaches after dedupe (raw no-op metrics remain 3 for the `background_noop`
warning), 0 progressing tools cancelled, and identical audit report JSON/fold
metrics on repeated fresh-store replay; audit shape asserts 25 denials,
background requests 5/noop 3/detached 2/foreground 1, nudges 5/loops 1, 3
wrapped passed records, observer cancellations 2, warnings
`policy_denial_pattern` counts `[4, 10, 10]`, `verify_nudge_loop` 1,
`background_noop` 3, `observer_cancellations` 2.

Test-harness notes (no product bugs were exposed; only harness adjustments):
actual `LlmRequest.tools` has no standalone `lane` tool (asserted listed core
tools are `read`/`glob`/`grep`/`code_intel`/`shell`/`job`), boot mission
recovery intentionally suppresses continuation when the root already has a
deliverable inbox row or live `runtime:auto_retry` wakeup (fixtures put
inbox/retry rows on a sibling session while checkpoint recovery runs on its own
root), and the observer ladder runtime worker records durable observer inbox
notes/checkpoints while `observer_repair` rows are written by the server
observer host notifier (ladder assertions read durable notes + checkpoint
ordering + sink event order). The test crate carries scoped test-only clippy
allows for readable scenario code.

## 7. Data model and migrations

### 7.1 Conventions and migration discipline

- Migrations are embedded `&str` entries in `escape-store/src/schema/mod.rs`
  with `Migration { id, sql, column_guard }`; each runs in its own transaction
  and its checksum is verified. `0001_wire` and every prior migration are
  immutable; checksum mismatch refuses to start.
- Current head is `0021_deploy_audit`; `0019`, `0020` and `0021` are shipped:
  - `0019_verification_ledger` (shipped) — `verification_record`, `verify_nudge`,
    `mission_checkpoint`, `mutation_record` + event projections.
  - `0020_mission_ledger` (shipped, `bf21f8a`) — `mission`, `mission_event`,
    `mission_plan_node`, `policy_denied`, `mission_delivery`; reuses the
    existing `verification_record.mission_id` (already in 0019) and reuses
    `mission_checkpoint`/`mutation_record` as-is (`column_guard: None`); P1
    runtime/projections populate their `mission_id` with resolved `mis_...` ids
    (P0 session-id fallback retained when no active mission exists).
  - `0021_deploy_audit` (shipped, `ea74265`) — `deploy_run` plus the corrected
    audit support indexes `job_audit_lane_queued ON job(lane, queued)` and
    `event_session_kind_created ON event(aggregate_id, type, created)`;
    `column_guard: None`.
- Column additions use `column_guard` (`ALTER TABLE ... ADD COLUMN` only when
  absent). New tables are additive; no existing table is dropped or narrowed.
- Duplicate primary key -> `Conflict`; list queries cap at 500 rows; timestamps
  are epoch-ms `INTEGER`; JSON columns are `TEXT` containing JSON.
- Projection tables are updated in the same SQLite transaction as the event
  (`Store::append_event` style). Upgrading an old DB seeds **no** fake ledger
  history; post-upgrade mutations/verifications establish state. A projection
  rebuild replays `mission_event` / `verification.*` / `policy.denied` in order.

### 7.2 `0019_verification_ledger` (P0 — shipped)

```sql
CREATE TABLE verification_record (
  id TEXT PRIMARY KEY,              -- ver_...
  created INTEGER NOT NULL,
  session_id TEXT NOT NULL,
  actor_agent TEXT,
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  scope TEXT NOT NULL,              -- root | subtree | paths
  paths_json TEXT,                  -- JSON array of path prefixes/globs when scoped
  command TEXT NOT NULL,
  recipe_id TEXT,
  job_id TEXT,
  tool_call_id TEXT,
  source TEXT NOT NULL,             -- shell | job | lane | recipe | subagent
  status TEXT NOT NULL,             -- passed | failed | timeout | cancelled
  exit_code INTEGER,
  duration_ms INTEGER,
  failure_signature TEXT,
  event_id TEXT UNIQUE,
  mission_id TEXT                   -- nullable in 0019; P1 reuses as mis_...
);
CREATE INDEX verification_repo_snapshot ON verification_record(repo_root, snapshot_hash, created);
CREATE INDEX verification_session_created ON verification_record(session_id, created);
CREATE INDEX verification_mission ON verification_record(mission_id);

CREATE TABLE verify_nudge (
  session_id TEXT NOT NULL,
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  blocker_key TEXT NOT NULL,
  count INTEGER NOT NULL,
  first_at INTEGER NOT NULL,
  last_at INTEGER NOT NULL,
  PRIMARY KEY (session_id, repo_root, snapshot_hash, blocker_key)
);

CREATE TABLE mission_checkpoint (
  id TEXT PRIMARY KEY,              -- chk_...
  mission_id TEXT NOT NULL,         -- root/session id fallback until P1 missions
  session_id TEXT NOT NULL,
  trigger TEXT NOT NULL,            -- observer.repair (P0); more triggers P1
  step INTEGER,
  state_json TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mission_checkpoint_mission_created ON mission_checkpoint(mission_id, created);

CREATE TABLE mutation_record (
  event_id TEXT PRIMARY KEY,        -- evt_... of mutation.recorded
  mission_id TEXT NOT NULL,         -- root/session id fallback until P1 missions
  session_id TEXT NOT NULL,
  actor_session_id TEXT NOT NULL,   -- falls back to session_id in P0 projection
  tool_call_id TEXT NOT NULL,       -- falls back to "" in P0 projection
  tool TEXT NOT NULL,               -- write | edit | patch | symbol_edit
  action TEXT NOT NULL,             -- fs.write
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  files_json TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mutation_mission_repo_created ON mutation_record(mission_id, repo_root, created);
CREATE INDEX mutation_repo_snapshot ON mutation_record(repo_root, snapshot_hash);
```

Projections in `crates/escape-store/src/event/project.rs` dispatch to
`event/project_mission.rs` in the same SQLite transaction as the durable event
and are idempotent (`INSERT OR REPLACE`/upsert): `verification.recorded` →
`verification_record`, `verification.nudge` → `verify_nudge` (upsert; preserves
`first_at`), `checkpoint.created` → `mission_checkpoint` (resolved mission id or
payload `sessionID` fallback when `missionID` is omitted), `mutation.recorded` →
`mutation_record`. Shipped P1 adds `verification.queued`/`verification.started`
upserts into `verification_record` (status `queued`/`running`, source `recipe`,
existing command preserved) and mission resolution/mirroring into
`mission_event` (payload `missionID` else active mission for the session root;
duplicate event id ignored; dense seq). Unknown kinds are unchanged; ephemeral
events write nothing and return seq 0. Store rows and queries are in
`crates/escape-store/src/verification.rs` (`VerificationRecordRow`,
`MutationRecordRow`, `StoredCheckpoint`; `list_verifications`, `nudge_count`,
`bump_nudge`, `list_mutations`, `insert_checkpoint`, `latest_checkpoint`,
`checkpoints_for_session`; list caps ≤ 500; duplicate checkpoint id → `Conflict`).

### 7.3 `0020_mission_ledger` (P1 — shipped, `bf21f8a`)

Shipped in `crates/escape-store/src/schema/extensions.rs` (`MISSION_LEDGER`) with
`column_guard: None`: creates `mission`, `mission_event`, `mission_plan_node`,
`policy_denied` and `mission_delivery` with the indexes below and reuses the
`0019` tables `mission_checkpoint`, `mutation_record` and
`verification_record` (no table/index recreated). Migration tests
`escape-store/tests/store/mission_ledger_migrations.rs` cover fresh 0020 and
0019→0020 upgrade preserving earlier checksums/rows.

```sql
CREATE TABLE mission (
  id TEXT PRIMARY KEY,              -- mis_...
  root_session_id TEXT NOT NULL,
  parent_mission_id TEXT,
  status TEXT NOT NULL,             -- active|paused|blocked|completed|failed|cancelled
  objective TEXT NOT NULL,
  constraints_json TEXT NOT NULL,
  capability_profile_json TEXT NOT NULL,
  budget_json TEXT NOT NULL,
  inbox_watermark TEXT,
  outbox_watermark TEXT,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL,
  version INTEGER NOT NULL DEFAULT 1
);
CREATE UNIQUE INDEX mission_root_active ON mission(root_session_id) WHERE status = 'active';
CREATE INDEX mission_parent ON mission(parent_mission_id);

CREATE TABLE mission_event (
  id TEXT PRIMARY KEY,              -- evt_...
  mission_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  created INTEGER NOT NULL,
  kind TEXT NOT NULL,
  session_id TEXT,
  actor_session_id TEXT,
  repo_root TEXT,
  snapshot_hash TEXT,
  data_json TEXT NOT NULL,
  UNIQUE (mission_id, seq)
);
CREATE INDEX mission_event_mission_created ON mission_event(mission_id, created);
CREATE INDEX mission_event_kind_created ON mission_event(kind, created);

CREATE TABLE mission_plan_node (
  id TEXT PRIMARY KEY,              -- pln_...
  mission_id TEXT NOT NULL,
  title TEXT NOT NULL,
  status TEXT NOT NULL,             -- pending|ready|in_progress|blocked|done|failed|cancelled
  depends_on_json TEXT NOT NULL,    -- JSON array of pln_ ids (acyclic, app-validated)
  owner_session_id TEXT,
  parent_id TEXT,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL
);
CREATE INDEX mission_plan_mission_status ON mission_plan_node(mission_id, status);

CREATE TABLE mission_checkpoint (
  id TEXT PRIMARY KEY,              -- chk_...
  mission_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  trigger TEXT NOT NULL,            -- turn.settle|step_limit|observer.repair|compaction|recovery|status|manual
  step INTEGER,
  state_json TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mission_checkpoint_mission_created ON mission_checkpoint(mission_id, created);

CREATE TABLE mutation_record (
  event_id TEXT PRIMARY KEY,        -- evt_... of mutation.recorded
  mission_id TEXT NOT NULL,
  session_id TEXT NOT NULL,
  actor_session_id TEXT NOT NULL,
  tool_call_id TEXT NOT NULL,
  tool TEXT NOT NULL,               -- write|edit|patch|symbol_edit
  action TEXT NOT NULL,
  repo_root TEXT NOT NULL,
  snapshot_hash TEXT NOT NULL,
  files_json TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mutation_mission_repo_created ON mutation_record(mission_id, repo_root, created);
CREATE INDEX mutation_repo_snapshot ON mutation_record(repo_root, snapshot_hash);

CREATE TABLE policy_denied (
  id TEXT PRIMARY KEY,              -- evt_... of policy.denied
  mission_id TEXT,
  session_id TEXT NOT NULL,
  actor_agent TEXT,
  tool_call_id TEXT,
  tool TEXT,
  action TEXT NOT NULL,
  resource TEXT NOT NULL,
  reason_code TEXT NOT NULL,
  alternative_json TEXT,
  source TEXT NOT NULL,
  message TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX policy_denied_session_created ON policy_denied(session_id, created);
CREATE INDEX policy_denied_mission_reason ON policy_denied(mission_id, reason_code);

CREATE TABLE mission_delivery (
  idempotency_key TEXT PRIMARY KEY,
  mission_id TEXT NOT NULL,
  direction TEXT NOT NULL,          -- 'in' | 'out'
  session_id TEXT,
  ref_id TEXT NOT NULL,
  created INTEGER NOT NULL
);
CREATE INDEX mission_delivery_mission ON mission_delivery(mission_id, created);
```

`verification_record.mission_id` and its `verification_mission` index already
exist in shipped `0019`; `0020` has `column_guard: None`. Existing
`session_inbox`/`job` rows remain the durable message/job stores;
`mission_delivery` (primary key `idempotency_key`, direction `'in'|'out'`)
tracks idempotency keys for recovery continuations (`resume:...`), step-limit
continuations (`continue:...`), async verification jobs (`verify:...`) and
provider retry schedules (`retry:...`); `claim_delivery` is `INSERT OR IGNORE`
returning whether the key was newly claimed and `count_delivery_prefix` counts
literal prefixes.

Store repository surface:

- `verification` (P0 — shipped, `crates/escape-store/src/verification.rs`):
  `list_verifications(repo_root?, snapshot_hash?, session_id?, limit)`,
  `nudge_count`, `bump_nudge` (absolute upsert preserving `first_at`),
  `list_mutations(repo_root, limit)`, `insert_checkpoint`,
  `latest_checkpoint(mission_id)`, `checkpoints_for_session(session_id, limit)`.
  Derived unverified state is computed in `escape-runtime`
  (`turn/verify/derive.rs::derived_unverified_states`).
- `mission` (P1 — shipped, `crates/escape-store/src/mission/{mod,types,repo,events,plan,audit}.rs`):
  rows `MissionRow`/`NewMission`/`MissionUpdate`, `MissionEventRow`/
  `NewMissionEvent`, `PlanNodeRow`/`NewPlanNode`, `PolicyDeniedRow`,
  `MissionDeliveryRow`; methods `create_mission` (mission + `mission.created`
  seq 1 in one tx), `get_mission`, `active_mission(root_session_id)`,
  `latest_mission(root_session_id)`, `update_mission` (validates
  `MissionStatus`, rejects a second active root with `Conflict`, bumps
  `version`/`updated`), `append_mission_event` (dense `MAX(seq)+1` + kind
  projections, duplicate event id `Conflict`), `mission_events(mission_id,
  after_seq, limit)`, `upsert_plan_node` (acyclic DAG validation, rejects
  self/cycles, forward deps allowed, appends `plan.node.upserted`),
  `set_plan_node_status`, `list_plan_nodes` (creation order, cap ≤500),
  `insert_policy_denied`, `list_policy_denied(session_id?, mission_id?, limit)`,
  `claim_delivery(idempotency_key, mission_id, direction, session_id?, ref_id,
  created) -> Result<bool, StoreError>`, `list_deliveries(mission_id, limit)`,
  `count_delivery_prefix(prefix)` (literal `substr` match). Event projections
  live in `crates/escape-store/src/event/project_mission.rs`.
- `deploy` (P2 — shipped, `crates/escape-store/src/deploy.rs`, root-exported
  `DeployRunRow`/`DeployPhaseUpdate`): `save_deploy_run` (validates non-empty
  id/service/repo/artifact/target; upsert), `get_deploy_run`,
  `update_deploy_phase` (phase/error/updated always written; optional path/
  digest fields only overwrite when `Some`; returns `None` when missing),
  `open_deploy_runs` (7 open phases, `created ASC, id ASC`),
  `list_deploy_runs(service_id?, limit)` (newest first, default 50, cap 500).
- `audit` (P2 — shipped, `crates/escape-store/src/audit.rs` +
  `src/audit/{verify,jobs,usage}.rs`, root-exported `PolicyAuditData`/
  `PolicyPatternCount`): `audit_policy`, `audit_verify`, `audit_background`,
  `audit_observer`, `audit_jobs`, `audit_usage`; bounded queries consumed by
  `escape-runtime/src/audit/**`.
  `audit_verify` hashes the repository's whole mutation ledger (the same
  `list_mutations(repo_root, 500)` basis `record_verification_observation` and
  `verification_snapshot_hash` use) while the reported unverified file set stays
  scoped to the tree's sessions, so a passing verification recorded for a tree
  matches even when other sessions mutated the same repository.

### 7.4 `0021_deploy_audit` (P2 — shipped, `ea74265`)

Actual DDL (`crates/escape-store/src/schema/extensions.rs` `DEPLOY_AUDIT`,
`column_guard: None`):

```sql
CREATE TABLE deploy_run (
  id TEXT PRIMARY KEY,              -- job_... (the deploy job id)
  service_id TEXT NOT NULL,
  repo_id TEXT NOT NULL,
  artifact_path TEXT NOT NULL,
  target_path TEXT NOT NULL,
  artifact_digest TEXT NOT NULL,    -- "" until staged; sha256 raw hex (64 chars) after staged
  previous_target_path TEXT,
  rollback_path TEXT,
  phase TEXT NOT NULL,              -- pending|staging|staged|swapping|restarting|verifying|succeeded|failed|rolling_back|rolled_back|rollback_failed
  error TEXT,
  created INTEGER NOT NULL,
  updated INTEGER NOT NULL
);
CREATE INDEX deploy_run_service_created ON deploy_run(service_id, created);
CREATE INDEX deploy_run_phase ON deploy_run(phase);

-- Audit support indexes (bounded on-demand queries; no new audit table).
CREATE INDEX IF NOT EXISTS job_audit_lane_queued ON job(lane, queued);
CREATE INDEX IF NOT EXISTS event_session_kind_created ON event(aggregate_id, type, created);
```

The design draft named `job(lane, queued_ms, started_ms)` and
`event(aggregate_id, kind, created)`, but those columns do not exist in the
shipped schema: `job` stores `queued` as epoch ms and keeps started time in
`payload_json` (`startedMs`), while `event` names its kind column `type`
(stored as `<kind>.<version>`, e.g. `session.step.ended.1`). The shipped
indexes above use the real columns and cover the same access paths; the
0021 migration test asserts their exact column order. `deploy_run` has no
`version`/`dry_run` columns (both live in the deploy job payload/metadata).
Upgrading a 0020 database journals 0021 without touching earlier migration
checksums or existing rows; reopening is idempotent.

The Session Audit report is computed on demand from these indexed tables
(`policy_denied`, `verification_record`, `verify_nudge`, `mission_event`,
`observer_repair`, `job`, `event`, `mission_checkpoint`); it adds no mutable
counter table.

### 7.5 Id prefixes and wire enums (additive)

| Prefix | Type | Example | Phase |
|---|---|---|---|
| `mis_` | Mission id | `mis_01H...` | P1 (shipped) |
| `wait_` | Wait id | `wait_01H...` | P0 (shipped) |
| `chk_` | Checkpoint id | `chk_01H...` | P0 (shipped; mission binding P1 shipped) |
| `ver_` | Verification id | `ver_01H...` | P0 (shipped) |
| `pln_` | Plan node id | `pln_01H...` | P1 (shipped) |

Existing prefixes (`evt_`, `ses_`, `msg_`, `per_`, `job_`, `snap_`, `gol_`,
`obs_`, `obr_`, `box_`, `lan_`, `prj_`, `psv_`) are unchanged.

Wire enums (serde lowercase where noted):

```rust
pub enum WaitKind { Shell, Subagent, Other }                 // "shell"|"subagent"|"other"
pub enum WaitStatus { Foreground, Detached, Completed, Failed, Cancelled, Timeout }
pub enum MissionStatus { Active, Paused, Blocked, Completed, Failed, Cancelled }
pub enum PlanNodeStatus { Pending, Ready, InProgress, Blocked, Done, Failed, Cancelled }
pub enum VerifyStatus { Queued, Running, Passed, Failed, Timeout, Cancelled }
pub enum VerifyScope { Root, Subtree, Paths }                // "root"|"subtree"|"paths"
pub enum DeployPhase { Pending, Staging, Staged, Swapping, Restarting, Verifying,
                       Succeeded, Failed, RollingBack, RolledBack, RollbackFailed }
```

`WaitKind`, `WaitStatus`, `VerifyScope` and `VerifyStatus` are shipped in P0
(`escape-types`); P0 emits `passed|failed|timeout|cancelled`. `MissionStatus`,
`PlanNodeStatus`, `CapabilityAction`, `CapabilityGrant`, `CapabilityProfile`,
`VerificationRecipe`/`RecipeScope` and `DEFAULT_RECIPE_TIMEOUT_MS` are shipped P1
types. `DeployPhase` (`escape-types::deploy`), `DeployPhasePayload`
(`payload/deploy.rs`, `TYPE="deploy.phase"`, `DURABLE=false`, v1) and the
Session Audit report types/thresholds (`escape-types::audit`) are shipped P2.

## 8. Wire, HTTP and SSE contracts

All new response/event JSON follows repo conventions: camelCase, acronyms kept
(`sessionID`, `toolCallID`, `waitID`, `targetID`, `canBackground`, `repoRoot`,
`snapshotHash`, `recipeID`, `jobID`, `reasonCode`), optional fields omitted
(never `null`), epoch-ms timestamps, prefixed ids. Existing routes and payloads
stay unchanged unless explicitly listed as additive optional fields. **Status:**
P0, P1 and P2 rows below are shipped. The generated wire types/openapi in
`../opencode` were not modified in Wave D (that sibling tree is not present in
this checkout); P2 wire shapes are the root-exported `escape-types` types below.

### 8.1 New and extended HTTP routes

| Method & path | Phase | Request | Success | Errors |
|---|---|---|---|---|
| `POST /api/session/{sid}/background` | P0 (preserved, shipped) | no body | `204` empty (success or no-op) | `404` missing session, `503` runtime unavailable |
| `GET /api/session/{sid}/waits` | P0 (shipped; `data/session/waits.rs`) | — | `200 {"waits":[WaitInfo...]}` | `404`, `503` |
| `GET /api/session/{sid}/mission` | P1 (shipped; `data/session/mission.rs`) | — | `200 {mission, plan:{nodes}, unverified:[...], checkpoint?}`; child resolves root mission | `404 SessionNotFoundError` / `404 MissionNotFoundError` (with `sessionID`), `503 ServiceUnavailableError` |
| `POST /api/session/{sid}/mission/checkpoint` | P1 (shipped; `data/session/mission.rs`) | no body | `200 {"id":"chk_...","trigger":"manual","created":...}` | same `404`/`503` |
| `GET /api/workspace` | P2 (shipped; `data/workspace.rs`) | — | `200` effective manifest summary (empty default `present:false` envelope when absent; optional fields omitted) | `500 WorkspaceManifestError` invalid manifest, `401` auth |
| `POST /api/job/deploy` | P2 (shipped; `data/job_deploy.rs`) | `{serviceID, repoID?, recipeID?, artifactPath?, targetPath?, version?, dryRun?, sessionID?}`; `?sessionID=` query also accepted | `201 {job, subscribed:true}` | `400 SchemaError` bad query/body, `404 ServiceNotFoundError`/`RepoNotFoundError`/`SessionNotFoundError`, `409 ConflictError` invalid/unconfigured/DB/version/recipe/target/budget (`resource`/`required`/`available`), `500 WorkspaceManifestError`, `503 ServiceUnavailableError`, `401` auth |
| `GET /api/session/{sid}/audit` | P2 (shipped; `data/session/audit.rs`) | `?scope=tree\|session&since=<epoch_ms>` (default `tree`, no since) | `200 SessionAuditReport` (bare report) | `400 SchemaError` bad scope/since, `404 SessionNotFoundError` missing session, `503 ServiceUnavailableError` store/runtime absent, `401` auth |

`WaitInfo` JSON example:

```json
{"id":"wait_01H...","sessionID":"ses_...","toolCallID":"call_...","kind":"shell","targetID":"job_...","canBackground":true,"status":"foreground","created":1760000000000}
```

Optional `detached`, `settled`, `reason` appear only when set. The shipped
`GET /waits` handler is `crates/escape-server/src/data/session/waits.rs` (reads
`Runtime::waits_snapshot`); `POST /background` stays in
`crates/escape-server/src/data/session/run.rs` and calls
`Runtime::request_background`. The shipped mission routes live in
`crates/escape-server/src/data/session/mission.rs` (`mission` and
`mission_checkpoint` handlers); both resolve the root mission for child
sessions, omit absent optional fields, and answer `MissionNotFoundError` (404
with `sessionID`) when no mission exists. `POST /mission/checkpoint` calls
`Runtime::mission_checkpoint(session, "manual", None)`. `POST /api/job` with
`kind:"deploy"` answers `400 BadRequestError` pointing to `POST /api/job/deploy`;
the `job` tool action `deploy` is the model-facing path. The workspace route
returns the `WorkspaceManifest` summary envelope (`present`, optional
`manifestPath`/`verification`); the audit route returns the bare report without
an envelope wrapper.

### 8.2 SSE / event stream

| Event | Durability | Phase | Payload |
|---|---|---|---|
| `session.wait.updated` | ephemeral v1 | P0 (shipped) | `{sessionID, wait: WaitInfo}` on register/detach/settle |
| `policy.denied` | durable v1 | P0 (shipped) | `{sessionID, assistantMessageID?, toolCallID?, tool, action, resource, reasonCode, alternative, message, source, missionID?}` |
| `verification.recorded` | durable v1 | P0 (shipped) | see 4.3.3 |
| `verification.nudge` | durable v1 | P0 (shipped) | `{sessionID, repoRoot, snapshotHash, blockerKey, count}` |
| `checkpoint.created` | durable v1 | P0 (shipped) | `{sessionID, checkpointID, missionID?, trigger, step?, state}` (`state` is a JSON object; optional fields omitted) |
| `mutation.recorded` | durable v1 | P0 (shipped) | `{sessionID, actorSessionID?, toolCallID?, tool, action, repoRoot, snapshotHash, files, missionID?}` |
| `verification.queued` / `verification.started` | durable v1 | P1 (shipped) | `{sessionID, id, repoRoot, snapshotHash, scope, paths?, recipeID?, jobID?}` |
| `deploy.phase` | ledger-only `durable=false` v1 (appended to `mission_event` when session/active mission resolves) | P2 (shipped) | `{jobID, serviceID, phase, error?}` |
| `job.deploy.phase` | ephemeral v1 | P2 (shipped) | `{jobID, serviceID, phase, error?}` (same `DeployPhasePayload` shape; `error` omitted when absent) |

P0 durable events (`verification.recorded`, `verification.nudge`,
`policy.denied`, `checkpoint.created`, `mutation.recorded`) commit to `event`
and project into `0019` tables in the same SQLite transaction; shipped P1 adds
durable `verification.queued`/`verification.started` rows and mirrors ledger
kinds into `mission_event`: `mission.*`/`plan.*` and `wait.*` are appended
directly by the runtime (`append_mission_event`; ledger-only `durable=false`
payloads), while `policy.denied`, `verification.*`, `checkpoint.created` and
`mutation.recorded` mirror from the store projection when a mission resolves.
P2 adds ledger-only `deploy.phase` (`DeployPhasePayload`, `DURABLE=false` v1,
appended directly to `mission_event` by the deploy executor, skipped when no
session/active mission resolves) and the ephemeral SSE `job.deploy.phase`
emitted on every persisted phase transition (after `Store::update_deploy_phase`,
before notify). No durable session-log `deploy.phase` event is emitted.
Ephemeral events (`session.wait.updated`, `job.deploy.phase`) are not persisted
and are not replayed; clients resync with the corresponding GET route
(`GET /waits` for waits; deploy state can be read through job status /
`deploy_run`).

Existing `/api/event` filtering by `?types=` continues to work; clients ignore
unknown event types and fields.

### 8.3 `ToolState` metadata additions

- Running: `{waitID, status:"running", job, ticket, lane, subscribed}` (shell),
  `{waitID, sessionID, status:"running", background?}` (subagent).
- Completed after detach: `{waitID, job, ticket, lane, status:"running",
  background:true, notify:true, subscribed:true}` (shell) or
  `{waitID, sessionID, status:"running", background:true}` (subagent).
- Error: `metadata.policy = PolicyDenial` (P0-5).

Existing keys (`job`, `sessionID`, `status`) are preserved so a legacy UI still
moves child/shell work into tasks.

### 8.4 Event payloads (`escape-types`)

All new payload structs implement `impl_event_payload!` with
`DURABLE`/`VERSION` matching the table above and live in
`crates/escape-types/src/payload/`. Shipped P0: `wait.rs` (`SessionWaitUpdated`),
`policy.rs` (`PolicyDenied`), `verification.rs` (`VerificationRecorded`,
`VerificationNudge`), `checkpoint.rs` (`CheckpointCreated`), `mutation.rs`
(`MutationRecorded`). Shipped P1 adds durable `verification.rs`
(`VerificationQueued`, `VerificationStarted`), ledger-only `durable=false`
`mission.rs` (`MissionCreated`, `MissionStatusChanged`, `MissionGoalUpdated`,
`MissionConstraintsUpdated`, `MissionCapabilityUpdated`,
`MissionCapabilityDelegated`, `MissionBudgetUpdated`), `plan.rs`
(`PlanNodeUpserted`, `PlanNodeStatusChanged`) and `wait.rs` additions
(`WaitRegistered`, `WaitDetached`, `WaitSettled`, `WaitBackgroundRequested`).
P2 adds `payload/deploy.rs` (`DeployPhasePayload`, `TYPE = "deploy.phase"`,
`DURABLE = false`, v1) and `audit.rs` (the report/threshold/warning types in
§6.3, root-exported). Shipped shared wire types exported at the crate root:
`WaitInfo`, `PolicyDenial`, `PolicyAlternative`, `VerifyScope`, `VerifyStatus`;
P1 adds `CapabilityAction`, `CapabilityGrant`, `CapabilityProfile`,
`MissionStatus`, `PlanNodeStatus`, `RecipeScope`, `VerificationRecipe`,
`DEFAULT_RECIPE_TIMEOUT_MS`; P2 adds `DeployPhase`, `SessionAuditReport` and
its section/threshold/warning types (`oc_types::audit`).

### 8.5 Errors

- Existing `StructuredError` wire shape is preserved. Denials keep
  `PermissionDeniedError`, `PolicyGuardError`, `ComplexModePolicyError` types
  (MCP/CLI may normalize) and add the structured `metadata.policy` plus the
  reason text in `message`.
- New routes use the standard error envelope with existing tags:
  `BadRequestError`, `SchemaError` (400 query/body validation), `ConflictError`
  (409), `NotFoundError`-style tags, `ServiceUnavailableError` (`503`),
  `UnauthorizedError` (`401`). Shipped mission routes add
  `MissionNotFoundError` (`404` with `sessionID` when a session has no mission)
  and reuse `SessionNotFoundError` (`404`) / `ServiceUnavailableError` (`503`).
  P2 adds `WorkspaceManifestError` (`500` with the manifest loader message),
  `ServiceNotFoundError` (`404`) and `RepoNotFoundError` (`404` for deploy).
  Budget refusals reuse `ConflictError` with `resource`/`required`/`available`
  extras. All structured error bodies omit null fields; no route returns an
  empty success for an unimplemented feature.

## 9. State machines

### 9.1 Wait

```
                 detach (request_background)
     ┌──────────────┐
     │  foreground  ├──────────────►  detached ──► completed | failed | cancelled
     │ (canBackground)              （terminal absorbing）
     └──┬───┬───┬────┘
        │   │   └───────────────► cancelled
        │   └───────────────────► timeout
        └───────────────────────► completed | failed
```

- Initial state is `foreground` for detachable waits, `detached` for explicitly
  background work (`canBackground = false`), or `foreground` with
  `canBackground = false` for `other`.
- Transitions are compare-and-set; first terminal/detach wins. A detach after
  terminal is a no-op; timeout/cancel after detach do not fire.

### 9.2 Mission

```
active ──► paused ──► active
  │  │        │
  │  │        └──────► cancelled
  │  ├──────► blocked ──► active
  │  │           └──────► failed
  │  │           └──────► cancelled
  ├─────────► completed (terminal)
  ├─────────► failed (terminal)
  └─────────► cancelled (terminal)
```

- `active` is unique per `root_session_id`.
- A follow-up after a terminal/blocked mission opens a new `active` mission with
  `parent_mission_id`; the prior mission is immutable for audit.
- **Shipped P1:** enforced by `oc_types::MissionStatus::can_transition_to` in
  `Store::update_mission`/`Runtime::set_mission_status`; same status is an
  idempotent no-op, invalid transitions return `StoreError::Invalid`, and
  `Runtime::ensure_active_mission` opens the new linked epoch on follow-up.

### 9.3 Plan node

```
pending ──► ready ──► in_progress ──► done
   │          │           │  │
   │          │           │  └─────► failed
   │          │           └────────► blocked ──► ready | failed | cancelled
   │          └────────────────────► cancelled
   └───────────────────────────────► cancelled
```

**Shipped P1:** `mission_plan_node.depends_on_json` is validated as an acyclic
DAG on write (`upsert_plan_node` rejects self-dependencies and cycles; forward
dependencies may name not-yet-existing nodes). Statuses are set explicitly via
`set_plan_node_status` and each change appends `plan.node.status.changed`;
automatic promotion of a node to `ready` when all dependencies are `done` is not
implemented (manual status updates).

### 9.4 Verification

```
queued ──► running ──► passed
   │          │  └────► failed
   │          │  └────► timeout
   │          └───────► cancelled
   └──────────────────► cancelled (cancelled before start)
```

**Shipped P1:** async recipe jobs move `queued -> running ->
passed|failed|timeout|cancelled` via durable
`verification.queued`/`started`/`recorded` events (watcher-enforced timeout
cancels the running job). Foreground tool/job evidence records
`passed|failed|timeout|cancelled` directly with `source` and optional
`toolCallID`/`jobID`.

### 9.5 Deploy (P2 — shipped)

```
pending -> staging -> staged -> swapping -> restarting? -> verifying -> succeeded
               |          |           |            |             |
               v          v           v            v             v
             failed    failed    rolling_back <- rolling_back  rolling_back
                                  -> rolled_back | rollback_failed
```

Normal path: `pending -> staging -> staged -> swapping` (with persisted
`previous_target_path`/`rollback_path`) -> `restarting` only when effective stop/
start hooks exist -> `verifying` -> `succeeded`. `dryRun` uses `pending ->
staging -> staged -> verifying -> succeeded` without swap/restart/health (live
untouched; verifying failure emits `rolling_back -> rolled_back` as a job
failure). Failures in `staging`/`staged` (and pending preflight/plan cancellation)
go to `failed` with live untouched; failures in `swapping`/`restarting`/
`verifying` emit `rolling_back` then restore the backup (or remove a newly
installed target without prior target) -> `rolled_back`, or `rollback_failed`
when restoration fails. Every transition is persisted to `deploy_run` before
the ledger/SSE notification. Boot recovery treats `pending/staging/staged` as
`failed` (cleanup staging) and `swapping/restarting/verifying/rolling_back` as
`rolling_back -> rolled_back|rollback_failed` restoring backup; terminal rows
are skipped, making repeated recovery idempotent. Staging root is
`<workspace>/.escape-agent/deploy-staging/<job_id>`, backup sibling is
`.<name>.deploy-rollback-<job_id>`, and the backup is retained on success.

### 9.6 Repair ordering

```
progress heartbeat resets overdue timer
   overdue (intervene_s)
      -> Notify (durable)
      -> Steer (boundary)
      -> Requeue (idempotent retry_tool; refuse -> Notify)
      -> Checkpoint (durable commit)
      -> destructive: CancelTool | RestartSubagent | Interrupt | CompactContext
         (only with no progress for hard window, >=1 non-destructive attempt,
          never parent with active children)
```

A failed checkpoint transaction blocks the destructive action and downgrades to
`Notify`.

## 10. Compatibility and migration

### 10.1 Additive-only surface

- Old routes preserved: `POST /api/session/{sid}/background` (204/404/503,
  idempotent), `POST /api/experimental/session/{sid}/wait`, flags routes and
  persisted `flags`/`subagentMode`/`maxDepth` metadata, permission routes/events,
  job routes/events, existing SSE frames.
- New routes, events and fields are additive; optional fields omitted; existing
  fields never renamed/narrowed. The wire sources are
  `../opencode/packages/client/src/promise/generated/types.ts` and
  `../opencode/packages/protocol/openapi.json`; Wave D did not modify them
  (the sibling checkout is absent here), so P2 wire shapes are defined by the
  root-exported `escape-types` structs and the manifests/contracts in this doc and
  `docs/17-interfaces.md`.
- Old flags/actors JSON still parses. `ActorHandle.background` was in-memory
  only; removing it has no persisted dependency. Complex core-tool preservation
  is a documented semantic change (Section 4.5); no persisted data changes.
- The old UI falls back to tool-part metadata / legacy message scanning only
  when the waits route is unavailable; the new UI uses server truth and
  preserves the legacy tool metadata keys.

### 10.2 Database upgrade

- Append-only migrations `0019`, `0020`, `0021`; `column_guard` for `ALTER`s;
  old DB upgrade seeds no fake ledger history. The first post-upgrade mutation
  and verification establish ledger state.
- Projections are rebuildable from events; a failed projection can be dropped
  and replayed without data loss. `verify_on_stop` stops consulting in-memory
  `TurnStats`/`ReliabilityState` heuristics after P0-3.
- `run`/`job` rows created before the upgrade keep working; deploy runs and
  mission rows only appear for new work. `0021_deploy_audit` is additive:
  upgrading a 0020 database adds `deploy_run` plus the two audit support
  indexes, preserves earlier migration checksums and existing job rows, and
  reopening is a no-op. `deploy_run` rows are durable and not pruned; terminal
  job rows remain subject to boot cleanup (`delete_terminal_jobs`).

### 10.3 Client behavior

- Unknown events/fields stay inert in the UI reducer (`docs/13`); the waits
  fold ignores events for other sessions and resyncs on reconnect.
- Child/worker sessions gain the background control scoped to their own waits;
  root-level behavior is unchanged for callers that relied on it.

## 11. Rollout order

Implementation lands in waves with independent gates and no stubs. **P0 items
below are shipped in Wave B (commits `4501e7b`..`fa9d04a`); P1 items are
shipped in Wave C (`bf21f8a`..`4821bab`); P2 items are shipped in Wave D
(`ea74265`, `d81fa37`, `99d5257`, `94a1b95`, `5f7360a`, `2a36eec`).**

1. **P0-1 / P0-5 — done** (`d1ed7a1`, `d8fadcc`) — path-aware secret guard +
   structured `PolicyDenial` types, `policy.denied` event, capability
   preservation.
2. **P0-3 — done** (`1483192`, schema `0019` in `4501e7b`) — verification
   classification, repo/snapshot ledger, `verify_on_stop` rewrite, radar scoping.
3. **P0-2 — done** (`fa9d04a` runtime/server, `c97de50` UI) — Wait Manager
   runtime, `ShellJobTool`/subagent wait hooks, `GET /waits`, SSE event, UI fold
   and legacy fallback.
4. **P0-4 — done** (`628d3a8` observer, `0b81db5` runtime) — progress
   heartbeats, `FlightStrip.last_progress_ms`, non-destructive repair ladder and
   checkpoint-before-destructive. (Supporting refactor: `f0aa26c` line-budget
   split.)
5. **P1 ledger — done** (`bf21f8a` schema/types/projections, `00e41f3` runtime
   service/checkpoints/routes, `423510c` recovery/resume/detached-shell bridge) —
   `0020_mission_ledger`, mission/plan/checkpoint/mutation/verification/policy/
   wait projections, kill -9 recovery, mission routes.
6. **P1 broker — done** (`0ecaf34`) — capability profile, single PDP, computed
   tool list, delegation, ACP/MCP parity.
7. **P1 async verification — done** (`f79e716`) — workspace recipe loader, job
   watch/metadata APIs, ledger statuses, nudge suppression, boot reattach.
8. **P1 continuity — done** (`9970e89`, `4821bab`) — mission-aware step
   extension, typed compaction state, durable same-model retry.
9. **P2 manifest — done** (`ea74265` types/store/migration/loader, `99d5257`
   manifest integration) — strict `.escape-agent/workspace.json`, `GET
   /api/workspace`, PDP `live_path_protected`/deploy gate/DB patterns, budget
   preflight, recipe repo scoping.
10. **P2 deploy — done** (`94a1b95`) — `JobKind::Deploy`, `deploy_run` repo,
    staged atomic swap/health/rollback, dry run, boot recovery, HTTP/tool/SSE/
    ledger, CLI wiring.
11. **P2 audit + fault suite — done** (`d81fa37` UI, `5f7360a` API, `2a36eec`
    suite/fixture) — `SessionAuditReport`/thresholds/warnings, UI panel,
    `fault_injection` scenarios 1–8, anonymized incident fixture.
12. **Final gates** — run by the fresh verifier after this docs commit:
    `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D
    warnings`, `cargo test --workspace`, UI unit/browser/typecheck/build
    checks, perf budgets. Wave D targeted gates are recorded in the worker
    handoffs; docs reconciliation is this commit.

Feature defaults are safe: new behaviors are on where they fix a reported
defect; manifest-driven deploy is opt-in by manifest. No phase ships a stub or
fake success; a missing capability returns a structured error.

## 12. Risks and mitigations

| Risk | Impact | Mitigation |
|---|---|---|
| Secret guard weakened and a real protected artifact slips through | Credential exposure | Extensive allowed/blocked corpus; path-position tests; symlink resolution; fail-before/pass-after regression for the false positive; keep exact-path `is_protected_secret_path` for explicit path fields. |
| Wait detach race / notification loss | Job runs with no result, or duplicate delivery | Atomic first-wins wait state; enqueue with `notify_on_finish` from the start; deterministic `msg_job_{job}_{sid}` idempotent delivery; wait settle on job terminal; tests for timeout-vs-detach and repeated detach. |
| Observer over- or under-escalation | Kills productive work or leaves a hung turn | Progress grace resets overdue; hard window before destructive actions; ladder requires a non-destructive attempt; repair budget unchanged; coordinator active-child rejection; checkpoint before destructive. |
| Verification classifier misses a wrapper or false-positives | Nudges loop or false confidence | Shared parser with metadata override (`verification: true`); manifest recipe authoritative; repo-root and snapshot scoping; nudge cap 2 persisted; pending async suppresses nudge. |
| Dual-write drift between event log and projections | Audit/state mismatch | One SQLite transaction per event + projection; dense per-mission `seq`; projections rebuildable from events; tests restart and replay. |
| Ledger growth and query cost | Commit latency / RSS budget | Indexes on `(mission_id, created)`, `(kind, created)`, `(repo_root, snapshot_hash, created)`; bounded queries (list cap 500); checkpoint compaction/retention later; commit p95/p99 gates in CI bench. |
| Deploy data loss | Broken live service or DB corruption | Staged build; same-filesystem atomic swap; backup + persisted rollback marker; health gate; live DB/WAL/SHM excluded from staging/verify; kill -9 recovery tests; preflight budgets. |
| Provider retry duplication | Duplicate turns or wrong model | `mission_delivery` idempotency keys; persisted attempt count; no model fallback; `Retry-After` honored; restart-mid-backoff fault test. |
| UI regression from removing message scanning | Missing spinner/blocking state | Server waits as truth + legacy tool-part metadata fallback + fold unit tests; existing Playwright coverage extended. |
| Compatibility break for existing routes | External clients fail | Preserve every existing route/event/field; additive optional fields only; new P2 routes/events are additive and documented in docs/17; generated wire sources in `../opencode` were not modified in Wave D. |

## 13. Test plan and acceptance matrix

### 13.1 Test policy

All tests are offline and deterministic: temp dirs, temp SQLite, fake
provider/HTTP/LSP/MCP/SSE servers, no API keys. Bug fixes get a regression test
that fails before and passes after. HTTP scenario tests live in
`crates/escape-server/tests/http.rs` (or its harness) once a route exists. Runtime
tests use `Harness::{new, new_with_tools, new_with_setup, restart}`; server
fault tests use `ServerHarness` / the fault-injection module. UI tests are unit
(`bun test` with solid-jsx preload) and Playwright end-to-end where noted.

### 13.2 Acceptance criteria mapping

| Criterion | Acceptance requirement | Primary tests |
|---|---|---|
| **P0-1** Secret guard (landed) | Path/token-aware guard; allowed corpus (`opencode*`, `escape*`, `ls escape*`, `find . -name 'opencode*'`, `**/escape*`, regex DB name, prompt markers, heredoc prose); blocked exact protected paths/globs/quoted/escaped/symlink/redirection; structured `protected_artifact` denial; fail-before/pass-after regression. | `crates/escape-tools/src/sandbox/protection.rs` units (`exact_operands_match_protected_markers_only`, `workspace_names_and_prose_do_not_match`, `globs_match_only_protected_artifacts`, `symlink_to_protected_artifact_is_detected`); `sandbox/tests.rs` (`secret_guard_regression_allows_workspace_globs_patterns_and_prose` fail-before/pass-after, `secret_guard_blocks_exact_protected_paths_and_quoted_forms`, `secret_guard_shell_operands_block_file_positions_only`, `secret_guard_returns_structured_denials`, patch/symbol_edit/code_intel/glob/grep/webfetch/job policy tests); runtime `turn_core/tools.rs::secret_guard_denial_is_structured_emitted_once_and_persisted` + MCP bridge parity. |
| **P0-2** Wait Manager (landed) | Foreground shell detach returns promptly, job continues, durable tool-part metadata, completion notification via inbox; foreground subagent detach watcher handoff; parallel waits all detach; timeout vs detach race; idempotent repeated detach; idle/404/503/204 compat; child-session semantics; UI server-wait derivation + legacy fallback; no message-scan blocking; no `primary()` gate. | Runtime `crates/escape-runtime/src/runtime/waits.rs` unit tests; `tests/steer_live/detach/{request_background,background_delivery}.rs` (`foreground_shell_detach_returns_promptly_and_job_finishes_in_background`); `escape-server/tests/http/{waits,waits_events,waits_shell,waits_parallel,waits_support}.rs` (`idle_session_waits_and_background_contract`, `timeout_settles_wait_and_later_detach_is_a_noop`, `foreground_shell_detach_returns_promptly_and_completes_in_background`, `parallel_foreground_waits_all_detach_and_settle`, `child_session_background_only_detaches_its_own_wait`); `tests/runtime/detach.rs`, `tests/data/commands/session_routes.rs`; UI `src/session/requests/waits.test.ts`, `test-browser/{session-waits,session-request-model,session-background}.test.ts`. |
| **P0-3** Verification (landed) | Classification corpus (`flock`, `timeout`, `env`, `nice`, `bash -lc`, `sh -c`, `xargs`, scripts, pipeline); metadata override; repo root with `/root` cwd; snapshot stable/change; repo isolation; subtree evidence without root shell; unchanged code no nudge; blocker cap 2; radar scoped; durable ledger survives restart; `verify_on_stop` reads ledger not heuristics. | `escape-runtime/src/turn/verify/{tests,tests_classify,tests_ledger}.rs` (`classifies_wrapped_verification_commands`, `rejects_non_verification_commands`, `metadata_override_marks_verification_and_carries_scope`, `repo_root_never_falls_back_to_bare_root_home`, `snapshot_hash_is_stable_when_unchanged_and_changes_on_mutation`); `tests/runtime/turn_core/verify_ledger.rs` (`mutation_and_verification_ledger_survives_restart`, `unchanged_code_is_not_nudged_after_passing_verification`, `repository_scoping_isolates_repo_a_and_repo_b`, `nudge_cap_persists_across_restart`, `subtree_evidence_from_child_satisfies_root_without_root_shell`); `verify_ledger_meta.rs::root_cwd_verification_resolves_cd_repo_not_bare_root_home`; `verify_on_stop` suite; `escape-store/tests/store/verification_ledger_{migrations,projection,checkpoint_mutation}.rs`; `escape-tools --lib radar`. |
| **P0-4** Liveness/repair (landed) | Progressing tool survives past `intervene_s`; silent tool escalates notify→steer→requeue→checkpoint→cancel; checkpoint row exists before cancel/restart/compact; coordinator with active child refuses parent interrupt; no duplicate destructive repairs; `retry_tool` wired. | `escape-observer` unit tests (`registry::tests::{recent_progress_resets_the_overdue_window,a_silent_strip_becomes_overdue_at_intervene_s,note_progress_updates_matching_running_strips_only,legacy_serialized_strip_deserializes_without_last_progress}`, `verdict::tests::ladder_repair_kinds_parse_and_round_trip`) and `escape-observer/tests/engine/ladder.rs` (`destructive_first_is_rejected_even_after_the_hard_window`, `destructive_is_accepted_after_non_destructive_attempt_and_hard_window`, `coordinator_with_active_child_rejects_parent_cancel`, `progressing_strip_is_not_overdue_past_intervene_deadline`); runtime `tests/observer_repairs/{ladder,liveness}.rs` (`notify_steer_checkpoint_then_cancel_with_duplicate_suppression`, `checkpoint_failure_aborts_cancel_and_falls_back_to_notify`, `retry_tool_and_requeue_wire_idempotent_and_non_idempotent_tools`, `coordinator_with_active_child_refuses_parent_interrupt`, `checkpoint_rows_exist_before_restart_and_compact`, `model_delta_heartbeat_refreshes_the_running_strip_and_is_throttled`, `job_output_writes_refresh_the_owner_session_progress`). |
| **P0-5** Capability/denials (landed) | L4 root retains core tools, edit family denied with `complex_side_effect_denied` + delegate alternative; shell-search builtin denies retained for `explore`/`heavy` with allowed piped shapers; ACP/MCP parity; `policy.denied` event + `metadata.policy`; old permission tests updated. | `escape-config/tests/config/builtin_agents.rs`; `escape-runtime/src/turn/permissions/tests.rs`; `tests/runtime/turn_core/tools.rs` (`explore_builtin_shell_search_denial_is_structured_and_pipelines_allowed`, `explore_session_permission_override_can_allow_denied_shell_search`, `secret_guard_denial_is_structured_emitted_once_and_persisted`, `shell_guard_denial_is_structured_and_emits_policy_denied`, MCP bridge core/deny parity); `tests/runtime/subagents/flags_heavy.rs`; `tests/runtime/subagents/coordinator/spawn_policy.rs::organizer_denies_lane_queue_while_allowing_lane_status`; `escape-server/tests/antigravity_acp_chat/complex.rs`; `escape-server` hook `data::antigravity_acp::turn_hook`. |
| **P1 ledger** (landed) | Event-sourced mission/plan/checkpoint/mutation/verification/policy/wait projections; derived unverified from ledger; kill -9 recovery; inbox/job no loss; idempotent side effects; follow-up epoch `parent_mission_id`; `GET mission` + `POST checkpoint`; detached-shell notification bridge. | `escape-store/tests/store/mission_{ledger,ledger_events,ledger_migrations,plan,audit_delivery,event_mirror,verification_projection}.rs`; runtime `tests/runtime/mission_{lifecycle,plan,mirror,wait_ledger,recovery_resume,recovery_dedup,recovery_verification}.rs`; `escape-server/tests/http/mission_{routes,errors}.rs`; `oc-cli/tests/detached_shell_notification.rs`. |
| **P1 broker** (landed) | Profile computation root/child/worker, explicit delegation, survives restart; single PDP with AST/path rules; precedence; computed tool list; reason codes/alternatives/events/audit; core never denied; ACP/MCP parity. | `tests/runtime/capability_{profile,pdp,delegation}.rs` (`root_child_worker_profiles_delegation_and_restart_persistence`, `computed_tool_lists_follow_profile_and_preserve_primary_core`, `capability_denial_emits_once_with_metadata_and_audit_row`, `root_core_actions_survive_stripped_profiles_and_non_core_is_gated`, `profile_scoped_write_and_patch_gating_on_paths_and_network`, `primary_core_tools_survive_complex_l4_with_structured_mutation_denial`, `spawn_capabilities_*`); `escape-tools` capability units; ACP hook tests; existing permission suites. |
| **P1 async verification** (landed) | Recipe enqueue/coalesce/idempotency; queued/running/terminal events; status mapping; stale snapshot keeps newer unverified; async suppresses nudge; job restart/kill -9 persistence; per-repo routing. | `escape-config/tests/workspace_recipes.rs`; `escape-jobs/tests/watch_metadata.rs`; `tests/runtime/verify_async_{pipeline,snapshot,recipes,restart}.rs` (`enqueue_emits_queued_started_recorded_and_maps_success`, `duplicate_enqueue_is_idempotent_and_per_recipe_keys_coalesce`, `failed_and_cancelled_jobs_map_to_terminal_statuses`, `recipe_timeout_cancels_job_and_records_timeout`, `stale_snapshot_records_its_own_evidence_only`, `auto_enqueues_recipe_and_suppresses_nudge`, `pending_verification_suppresses_nudge_on_next_turn`, `per_repo_recipe_routing_enqueues_each_repo_recipe`, `sync_recipe_does_not_auto_enqueue_and_nudge_cap_applies`, `restart_reattaches_queued_verification_and_records_once`). |
| **P1 continuity** (landed) | Step extension on progress; hard-cap checkpoint + resume; replay no double grant; thrash stops; compaction preserves typed state + one started→ended pair; provider 429/503 durable same-model retry with restart mid-backoff. | `turn_core/mission_budget.rs`, `mission_budget_resume.rs`, `mission_compaction.rs` (`mission_extension_extends_mid_plan_on_progress`, `mission_extension_clamps_to_max_steps`, `mission_extension_does_not_override_thrashing_with_open_plan`, `restarted_turn_replays_mission_grants_without_double_grant`, `hard_cap_checkpoint_schedules_idempotent_continuation_and_resumes`, `step_limit_continuation_is_bounded_and_yields_visibly_at_the_cap`, `compaction_preserves_typed_mission_state_and_rehydrates_profile`); `reliability/durable_retry*.rs` (`restart_mid_backoff_resumes_same_model_without_duplicate`, `restart_preserves_attempt_count_and_backoff_escalation`, `interrupt_cancels_restored_pending_retry`, `progress_clears_retry_streak_and_next_failure_starts_at_attempt_one`, `explicit_retry_after_is_honored_and_resumes_same_model`, `backoff_schedule_and_max_attempts_are_preserved`, `consumed_restored_retry_job_is_cleaned_up_without_rehydration`). |
| **P2 manifest** (shipped, `ea74265`+`99d5257`) | `.escape-agent/workspace.json` parse/validate; multi-repo roots, recipes, protected/live paths, services, budgets; `GET /api/workspace`; `live_path_protected` + deploy gate + DB/WAL/SHM patterns; budget preflight refusal; recipe repo scoping. | `escape-config/tests/workspace_manifest{,_hooks,_paths,_validation}.rs` (`full_manifest_parses_jsonc_and_resolves_paths`, `manifest_serializes_as_summary_envelope_with_optional_omission`, `absent_manifest_returns_defaults_and_empty_summary_envelope`, `service_hooks_accept_restart_flat_shape_and_field_fallbacks`, `repo_paths_live_artifact_and_target_must_stay_inside_workspace_root`, `invalid_globs_are_rejected`, `version_must_be_one_when_present`, `duplicate_ids_are_rejected`, `dangling_repo_and_service_references_are_rejected`); `escape-runtime/tests/runtime/capability_manifest.rs` (`manifest_live_and_protected_paths_deny_write_edit_and_allow_read`, `manifest_live_paths_deny_shell_job_protected_and_db_sidecars`), `capability_deploy_gate.rs` (`deploy_denied_without_manifest_service`, `deploy_allowed_with_manifest_service_and_grant_then_denied_when_grant_removed`, `mission_profile_protected_paths_keep_capability_not_in_profile`), `verify_async_repo_manifest.rs` (`workspace_root_manifest_repo_verification_routes_by_repo_root`); `escape-jobs/tests/budget.rs`; `escape-server/tests/http/workspace_routes.rs`, `workspace_budget.rs`. |
| **P2 deploy** (shipped, `94a1b95`) | `JobKind::Deploy` phases; staged failure leaves live untouched; health/hook/verify failure rolls back; crash before/after swap recovery; live DB/WAL/SHM untouched; protected path denial for normal tools; deploy HTTP/tool/SSE/ledger phases; dry-run; budget preflight refusal. | `escape-jobs/tests/deploy.rs` (`deploy_kind_serializes_as_deploy`, `deploy_dispatches_registered_runner_persists_and_notifies`, `missing_deploy_runner_fails_job_with_structured_message`, `deploy_cancel_before_dispatch_and_held_state`, `deploy_timer_fires_and_dependency_promotes`, `deploy_jobs_never_merge_split_or_coalesce`, `restore_preserves_deploy_kind_and_fails_interrupted_running`); `escape-store/tests/store/deploy_run{,_migrations}.rs`; `escape-runtime/tests/runtime/deploy{,_faults,_crash,_tool}.rs`; `escape-server/tests/http/deploy_{routes,404,auth}.rs`; `fault_deploy::*` (scenario 7). |
| **P2 audit** (shipped, `5f7360a`+`d81fa37`) | `GET /api/session/{sid}/audit` schema, scope tree/session, since, bounded queries; all 8 threshold warnings; 400/404/503/401; UI panel renders deterministic sections, warning banner, refresh and errors, ignores unknown fields. | `escape-store/tests/store/audit_{queries,jobs,verify_usage}.rs`; `escape-runtime/tests/runtime/audit_warnings.rs`; `escape-types/tests/audit_report.rs`; `escape-server/tests/http/audit_{routes,errors}.rs`; UI `src/session/audit/audit.test.ts` (32 tests) and `test-browser/session-audit.test.ts` (2 tests). |
| **P2 fault/replay** (shipped, `2a36eec`) | Scenarios (1)–(8) in Section 6.4; anonymized fixture asserts 0 capability loss, 0 effective no-op detach after dedupe, progressing tools not cancelled; deterministic replay. | `crates/escape-server/tests/fault_injection.rs` + 20 modules (17 tests listed in §6.4); `crates/escape-testkit/fixtures/mission-runtime/{incident.jsonl,README.md}`. |
| **Gates** | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` green; UI unit/browser/typecheck/build; docs-to-shipped reconciliation; perf budgets not regressed. | Fresh verifier after this docs commit; `oc-bench` idle-rss; `ui/perf/check-dist-budget.mjs` (Wave D build 85.7 MiB / 193.9 KiB entry gzip / 73 preloads). |

### 13.3 Scenario-level assertions (fault suite — shipped, `2a36eec`)

Wave B P0 and Wave C P1 matrix rows above are landed and covered by the cited
tests; the fault-injection/replay suite (`crates/escape-server/tests/fault_injection.rs`
+ 20 modules, 17 tests) is landed and covers scenarios (1)–(8):

1. **Session scenario** — `fault_session_scenario::session_scenario_denial_detach_verify_ladder_completion`,
   `fault_verification_wrap::wrapped_verification_corpus_records_passed_for_repo_snapshot`:
   denial returns reason+alternative and core tools remain listed (live file
   untouched); foreground shell detach returns promptly and the job completes
   via durable inbox `<job-completed>`; wrapped `flock ... cargo test` (plus
   `timeout`/`bash -lc`/`sh -c`/`xargs` corpus) records a passed verification
   for the repo snapshot with no nudge; observer ladder applies notify/steer/
   checkpoint durable notes in order (destructive-first refused); mission
   completes with checkpoint.
2. **Kill -9 mid-mission** — `fault_restart_child::kill_child_entry` (real child
   commits state, parent SIGKILLs with `/bin/kill -9`, asserts signal 9) +
   `fault_restart_mission::sigkill_preserves_mission_ledger_and_recovers_once`:
   after SQLite reopen the mission/checkpoint/verification/mutation/inbox/
   queued job/retry job survive; exactly one recovery continuation per
   `(mission, checkpoint)` (sibling inbox row used because recovery skips a
   root that already has deliverable inbox/live auto-retry wakeup); second
   restart keeps one continuation/claim/checkpoint with no duplicate inbox.
3. **Provider 429/503** — `fault_provider_retry::in_step_multi_key_rotation_stays_on_same_model`,
   `retry_after_durable_retry_survives_restart_and_resumes_same_model`,
   `service_unavailable_503_schedules_durable_retry_without_fallback`: 429
   rotates primary→backup on the same model with one assistant row and no
   fallback; explicit Retry-After 120 s persists a delayed retry job and
   restart resumes same model/key with attempt 1 and no duplicate schedule;
   three bounded 503 transport attempts schedule a durable retry with no
   fallback.
4. **Step limit** — `fault_step_limit::progress_extends_to_mission_cap_then_hard_cap_continuation`,
   `replay_grants_no_second_extension`: base grant 1 + mission grant 1 reach
   cap 4/maxSteps clamp, hard cap writes `step_limit` checkpoint + one
   continuation keyed `continue:{mission}:{checkpoint}`; replay of recorded
   grants caps at 4 with no new grant events.
5. **Compaction** — `fault_compaction::compaction_preserves_typed_mission_state_with_one_pair`:
   `<mission-state>` carried in compaction request, compaction row keeps typed
   `missionState`, exactly one `started`+`ended` pair with zero failed, two
   distinct pre/post `compaction` checkpoints, post-compaction request uses
   the restricted profile.
6. **Timeout/detach race** — `fault_timeout_observer::detach_wins_timeout_race_and_job_survives`,
   `silent_tool_escalates_ladder_in_order`,
   `fault_observer_progress::progressing_build_is_not_cancelled_by_observer`:
   detach wins and the wait stays detached past the 300 ms timeout while the
   job completes; silent tool escalates ladder in order with durable
   observer notes/checkpoints and `checkpoint.created` before
   `session.tool.failed`; progressing build produces no observer cancel.
7. **Deploy fault** — `fault_deploy::staging_and_health_failures_leave_live_and_db_sidecars_untouched`,
   `dry_run_and_db_target_rejection`,
   `crash_after_swap_recovers_rolled_back_idempotently`: staging failure phases
   `pending/staging/failed` with live+DB/WAL/SHM unchanged; health failure
   phases `...rolling_back/rolled_back` restoring live with sidecars untouched;
   dry-run succeeds without backup/live change; `.db`/`.sqlite-wal`/
   `.sqlite-shm` targets/artifacts rejected; seeded `swapping/verifying` run
   recovers `rolled_back` restoring backup/removing staging, DB untouched,
   second call 0 changes.
8. **Replay** — `fault_replay_fixture::incident_fixture_replay_zero_capability_loss_and_deterministic`:
   fixture seeded through real projections into temp SQLite, real
   `build_session_audit_report` (tree scope, fixed generated, high fake probe)
   + fold asserts 0 capability loss/0 denials without alternative/0 effective
   no-op detach after dedupe/0 progressing tools cancelled; audit asserts 25
   denials, background 5/3/2/1, nudges 5/loops 1/3 wrapped passed, observer
   cancellations 2, warning counts `[4,10,10]` policy patterns + nudge loop 1 +
   background noop 3 + cancellations 2; repeated fresh-store replay produces
   identical report JSON and fold metrics.

## 14. Performance

The Mission Runtime is additive work on durable boundaries, not on streaming hot
paths. Budgets in `docs/15` stay release gates; changes are measured with
`oc-bench` and the web dist budget script.

**Wave B (P0) shipped notes:** heartbeats are in-memory and throttled ≤ 1/s
(`runtime/liveness.rs`, `ObserverEngine::note_progress`) with no DB writes;
`WaitManager` is an in-memory per-session map and `GET /waits` only reads active
waits; durable `mutation.recorded`, `verification.recorded`,
`verification.nudge`, `policy.denied` and `checkpoint.created` each add one
indexed row/projection in the existing durable commit transaction (one
transaction per event; ephemeral events write nothing). **Wave C (P1) shipped
notes:** mission ledger events add one indexed `mission_event` row + same-tx
projections (`event/project_mission.rs`); `mission_delivery` claims are one
`INSERT OR IGNORE` primary-key insert; checkpoint state reads bounded lists
(plan nodes, unverified states, waits, open jobs/children, checkpoint rows);
async verification reuses the job conveyor with one watcher task per
verification id (`JobService::watch`, job metadata); durable retry sync-persists
only the Scheduled/Cancelled job snapshot (`Store::save_job`).

**Wave D (P2) shipped notes:** manifest discovery/validation is a local JSONC
read per profile computation/route request and is not cached; PDP path checks
are in-memory glob/normalization matches; budget preflight samples `/proc/meminfo`
and `df -Pk` only for heavy/cargo/deploy enqueue paths (bounded 2 s subprocess
timeout, skipped on unknown probe samples); deploy staging/swap/health runs off
the turn loop in the job worker with synchronous `deploy_run` phase writes at
transition boundaries and copy filtering that excludes `.git`, `target`,
live/protected paths and DB sidecars; Session Audit executes bounded indexed
`COUNT/GROUP BY/MAX/LIMIT` queries (recent ≤ 20; jobs/observer/mutations/
verifications ≤ 500 newest; per-session usage events ≤ 500 newest) with no
mutable counter table and no full-history scan; the UI audit panel fetches on
demand only. Wave D UI build (`bash ui/build.sh`) passed the dist budget at
**85.7 MiB total, 0 maps, 193.9 KiB entry gzip, 73 preloads, 1.38 MiB SW
precache** (budgets: 110 MiB, 220 KiB, ≤75 preloads, 3 MiB). No `oc-bench`
benchmark regression was reported by Wave D (the fresh verifier records the
workspace gate run after this docs commit); Wave C recorded the full workspace
gate (112 suites, 2057 passed, 2 ignored).

| Area | Risk | Design constraint | Budget impact |
|---|---|---|---|
| Durable commit | Extra projection inserts per event | One transaction per event; small indexed inserts; no extra fsync; heartbeat has **no** DB writes (P0-4) | Commit p95 ≤ 2 ms, p99 ≤ 10 ms unchanged. `verification.recorded`/`mutation.recorded` each add one row + 1–2 indexes. |
| SSE fanout | New events (`session.wait.updated`, `policy.denied`, etc.) | Serialize once, fan out `Arc<Bytes>`; ephemeral wait event is small; `/api/event` filter skips excluded types before encode | SSE per subscriber ≤ 64 KB; fanout CPU ≤ 1 ms p95 @100 subscribers. |
| Idle RSS | Wait registry, mission cache | Registry entries removed on terminal settle; no full transcript caching; bounded list queries | Idle RSS ≤ 60/80 MB; per-session in memory ≤ 250 KB. |
| Ledger growth | Unbounded mission_event/mutation rows | Indexed by `(mission_id, created)` and `(kind, created)`; checkpoint retention/compaction documented; list cap 500 | History load per step remains O(new rows), ≤ 2 ms p95; DB/page cache ≤ 32 MB. |
| Audit queries | On-demand aggregation | Bounded indexed queries with `since`/`scope`; no scan of full history; no mutable counters | Query latency routed within request timeout; response bounded by report schema. |
| Startup | Mission/deploy rehydration | Boot reads only open missions/deploy runs + latest checkpoint per mission; no network calls | Listen→ready ≤ 1 s; startup network calls 0 on critical path. |
| Progress heartbeats | Tick storms | Throttled ≤ 1/s per source, coalesced, in-memory only | No measurable idle CPU increase (< 0.5 % gate). |
| Deploy | Atomic swap/fsync latency | Off the turn loop (job worker); phase persistence synchronous only at swap boundaries | Does not affect durable commit budget for session events outside deploy. |
| UI | New panel/waits fold | Fetch on demand; unknown fields ignored; no new dependencies; no new global store | Web dist budgets in `docs/15#web-bundle` (110 MiB total, 220 KiB entry gzip, ≤ 75 preloads) not regressed. |

`oc-bench` results are compared against `bench/baseline.json`; a >10 % regression
needs a `perf:` justification (`docs/15`). The session-scenario fault test
doubles as a smoke check that no per-step full-history read was introduced.

## 15. Documentation updates

When this design lands (per wave), the following docs are updated in the same
change so prose matches shipped behavior. Wave B P0 reconciled docs 17, 04, 13,
33 and README; Wave C P1 reconciled docs 17, 04, 33, 05, 14, AGENTS/README and
this document; Wave D P2 reconciled docs 17, 04, 13, 33, 14, 03, 08, 12, 15,
29, 05, AGENTS, README (root and docs index) and this document.

| Doc | Update |
|---|---|
| [17 — interfaces](17-interfaces.md) | `## Mission Runtime (P0/P1/P2 shipped)` marks P0/P1/P2 interfaces shipped: ids/types/payloads including `DeployPhase`/`DeployPhasePayload`/audit types, `0019`/`0020`/`0021` tables/repos, runtime deploy/audit APIs, workspace manifest types, routes/SSE, harness rules, residual/compat notes (generated wire types/openapi not modified). |
| [04 — agent runtime](04-agent-runtime.md) | P0+P1+P2 sections marked shipped; P2 adds workspace manifest protections, Safe deploy lifecycle/recovery/crash rollback, audit self-diagnostics. |
| [13 — UI](13-ui.md) | Server wait truth shipped; Session Audit panel shipped (menu/command, sections, warnings, error states, unit/browser tests, build budget); deploy phase backend events shipped, focused UI phase display not implemented (residual). |
| [33 — jobs](33-jobs.md) | P0/P1/P2 shipped: `JobKind::Deploy` phases/runner/recovery/dryRun/route/tool/SSE/ledger/preflight/DB protection, lock-wait audit index/p95, manifest budgets/protected paths, retention/pruning note. |
| [05 — subagents](05-subagents.md) | Harness orchestration rules shipped (`1a20e88`, updated for multi-instance `foreman`): organizer Level 4 gate/nesting, multi-instance toggle-gated `foreman`, sibling `allow_peers`, foreman direct/topic, key-health selections; cargo lane protocol heading. |
| [14 — config & permissions](14-config-permissions.md) | Complex restriction corrected to side-effect mutation tools only; organizer Level 4 gate; capability profile/PDP precedence, builtin shell-search deny rationale; full workspace manifest paths/protected/live/services/budgets, PDP `live_path_protected`/DB-WAL-SHM/deploy gate, validation/errors. |
| [03 — storage](03-storage.md) | Migration list updated through `0021_deploy_audit` with actual `0019`/`0020`/`0021` tables/indexes (corrected `job(lane, queued)` and `event(aggregate_id, type, created)` audit indexes). |
| [08 — goals & observer](08-goals-observer.md) | Non-destructive repair ladder and progress-aware liveness replace elapsed-only expectations; checkpoint-before-destructive; observer repair/audit source note. |
| [12 — tools](12-tools.md) | Path-aware secret guard, structured denials, shell background detach through Wait Manager; P2 `job` deploy action and manifest live/protected path denials. |
| [15 — performance](15-performance.md) | Ledger/heartbeat/audit resource notes, deploy/audit bounded-query notes and Wave D measured UI build/Audit/benchmark status. |
| [29 — step budget](29-step-budget.md) | Mission-aware budget extension (`session.execution.mission_step_extended`), hard-cap checkpoint continuation and follow-up notes. |
| [README](README.md) | Row 34 describes P0+P1+P2 shipped; root README refreshed with shipped mission runtime capabilities, workspace crates, build/test commands and docs links. |

Doc rules from `docs/README.md` continue to apply: wire compatibility is
defined by the generated types/openapi, optional fields are omitted, ids are
opaque prefixed strings, and no feature is done without a kill -9 restart test.
