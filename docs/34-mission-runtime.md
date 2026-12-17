# 34 — Mission Runtime

Status: **P0 (§4.1–§4.5) is implemented and shipped (Wave B, commits
`4501e7b`..`fa9d04a`); P1 (§5) is implemented and shipped (Wave C, commits
`bf21f8a`, `00e41f3`, `423510c`, `0ecaf34`, `f79e716`, `9970e89`, `4821bab`,
plus harness rules `1a20e88`); P2 (§6) remains design target — not yet
implemented.** "Current behavior (defect)" paragraphs preserve the pre-P0
historical baseline and name the old code paths; each phase section's
"Shipped (Wave ...)" paragraph and the source are normative for landed
behavior. `docs/17-interfaces.md` and the source win when prose disagrees. P2
tables, routes and migrations below are design targets, not shipped claims.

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
| Blocked artifact | A search/product glob (`opencode*`, `escape*`) was rejected by the secret guard as if it named a protected credential artifact. | `wildcard_token_marker` in `crates/oc-tools/src/sandbox/protection.rs:58-103` matches wildcard tokens by first-5-char prefix and substring, with no path or token position context. |
| 25 permission denials | Denials returned a single flat message with no machine-readable reason or alternative path, so the agent retried variations instead of delegating. | `authorize` in `crates/oc-runtime/src/turn/permissions/authorize.rs:164-221` maps deny to one `StructuredError` string; no `reasonCode`, no alternative, no `policy.denied` event. |
| No-op background | Pressing background during a running build returned `204`, but the turn kept blocking until timeout; the button appeared to work. | `POST /api/session/{sid}/background` (`crates/oc-server/src/data/session/run.rs:38-58`) calls `Runtime::request_background`, which sets `ActorHandle.background: AtomicBool` (`crates/oc-runtime/src/runtime/actor.rs:12-35`). Shell foreground wait (`ShellJobTool::await_job`, `crates/oc-runtime/src/job/shell_tool.rs:193-237`) never reads that flag; only the subagent wait does (`crates/oc-runtime/src/subagent/wait/child.rs:214-218`). |
| Verify nudge loop | `verify_on_stop` kept nudging about a repo the turn never touched, or nudged after wrapped verification (`flock`, `bash -lc`, `xargs`, scripts) that the classifier could not see. | Verification recognition (`turn/verify/shell_verify.rs:9-107`, `shell_parse.rs:9-64`) has no `flock`, `xargs`, script or arbitrary wrapper support; evidence is volatile `TurnStats` (`turn/stats.rs:8-28`) and tree-root-only in-memory `SupportReliabilityState` (`runtime/reliability/state.rs:5-17`). |
| Cancelled builds | The observer cancelled a progressing `cargo build`/`cargo test` because liveness only tracked turn-level activity. | `last_activity_ms` updates only on observe start/settle, host flags and model admission (`crates/oc-observer/src/engine/run.rs:27-90,256`); streaming deltas, tool stdout and job log writes are invisible. `FlightStrip` (`crates/oc-observer/src/registry/strip.rs:193-196`) is strictly elapsed-since-start. |
| Fragmented state | Goal, plan, mutations, verification, waits and policy denials lived in five places (transcript, `TurnStats`, in-memory reliability state, `job` rows, `session.metadata`). A restart or compaction lost the thread. | No mission ledger exists. `Retry`/`goal` continuations are point fixes (`runtime/reliability/goal.rs:108-236`) and compaction re-summarizes prose. |
| Capability loss | Complex Level ≥ 2 stripped `read`, `glob`, `grep`, `code_intel`, `shell`, `job`, `lane` from the primary root. | `session/instructions.rs:7-27` restricted list; stripping repeated in `session/refresh.rs:208-222`, `compaction/inbox.rs:312-331`, `pressure.rs:52-76`, `turn/tools/run/execution.rs:47-66`, ACP hook (`oc-server/src/data/antigravity_acp/turn_hook/hook.rs:118-124`) and MCP bridge (`turn/mcp_bridge.rs:111,236`). |

### 1.2 Verified current-code facts (pre-Wave-B baseline for the design)

- **Wave B update**: migration head is `0019_verification_ledger`
  (`verification_record`, `verify_nudge`, `mission_checkpoint`, `mutation_record`);
  P0 adds WaitManager, durable verification/mutation/checkpoint events,
  progress-aware observer repair and structured `PolicyDenial`. Remaining bullets
  in this section describe the original baseline.
- **Workspace**: `/root/escape-agent` is the Cargo workspace root, 18 members
  (`oc-types`, `oc-alloc`, `oc-store`, `oc-config`, `oc-llm`, `oc-runtime`,
  `oc-tools`, `oc-observer`, `oc-subagents`, `oc-jobs`, `oc-mcp`, `oc-lsp`,
  `oc-plugin`, `oc-antigravity`, `oc-pty`, `oc-server`, `oc-testkit`, `oc-cli`).
- **Store**: migrations run through `oc-store/src/schema/mod.rs:28-119`; current
  head is `0018_goal_wait_until`; `0001_wire` checksum is frozen; new migrations
  append (`0019+`). `event` log (`oc-store/src/event/mod.rs:63-207`) has dense
  per-aggregate `seq`, persists+projects in one transaction, and `Runtime::emit`
  (`oc-runtime/src/runtime/events.rs:10-48`) publishes durable events only after
  commit.
- **Jobs**: `job` table stores durable snapshots (`docs/33`), `JobKind` is
  `command|prompt|restart`, `JobState` has `scheduled|waiting_dep|held|queued|
  running|pending_restart|succeeded|failed|cancelled|merged`. Completion
  notifications use durable inbox rows with deterministic id
  `msg_job_{job}_{sid}` (`oc-cli/src/job/delivery.rs:31-76`), duplicate ->
  `Conflict` ignored, so delivery is idempotent.
- **Tool parts**: `ToolState::Running{input, metadata}`,
  `Completed{input,output,metadata}` and `Error{error,metadata}` exist in
  `oc-types/src/message/assistant.rs:30-59`. `report_tool_progress`
  (`turn/tools/mod.rs:41-52`) -> `apply_tool_progress`
  (`turn/tools/outcome.rs:38-69`) durably persists metadata and publishes
  ephemeral `session.tool.progress`; today only subagent spawn/continue/partition
  report progress.
- **Observer**: `RepairKind` (`crates/oc-observer/src/verdict/mod.rs:72-106`) includes
  `retry_tool`, `cancel_tool`, `restart_subagent`, `compact_context`,
  `switch_model`, `repost`, `request_budget_extension`; runtime `retry_tool`
  returns "not wired into runtime yet" (`crates/oc-runtime/src/observer/repair.rs:203-205`).
  Repair budget is 5/10 min, 2/target (`observer/engine/repair.rs:128-187`).
  `is_strip_overdue` (`observer/engine/wake.rs:17-32`) exempts a strip while a
  direct child is busy; it does not know about tool/job progress.
- **verify_on_stop**: nudge path in `turn/run/after.rs:143-195`, `verify_nudges
  < 2`, radar scoped to `turn.directory` (`oc-tools/src/code_map/radar/mod.rs:104-175`,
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
- The Mission Runtime does not replace `oc-jobs`, `oc-observer`, `oc-subagents`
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
  HTTP scenarios go through `oc-server/tests/http.rs` once a route exists.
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
│ oc-server                                                                   │
│  session routes (+ /waits) · mission routes · workspace · audit · deploy    │
│  SSE bus, durable event stream (/api/event)                                 │
└───────────────────────────────────▲────────────────────────────────────────┘
                                    │
┌───────────────────────────────────┴────────────────────────────────────────┐
│ oc-runtime                                                                  │
│  WaitManager · Capability/PDP · Verification recorder · Liveness heartbeats │
│  Observer repair ladder · Mission/Checkpoint coordinator · Turn hooks       │
│  oc-jobs JobService (Command/Prompt/Restart + Deploy)                       │
└──────────┬───────────────────────────────┬─────────────────────────────────┘
           │                               │
┌──────────▼───────────────┐    ┌──────────▼─────────────────────────────────┐
│ oc-store (SQLite WAL)    │    │ oc-config / oc-tools                       │
│  0019 verification ledger│    │  workspace manifest (.escape-agent/        │
│  0020 mission ledger     │    │  workspace.json) · path-aware secret guard │
│  0021 deploy + audit     │    │  shell parser / wrapper stripping          │
└──────────────────────────┘    └────────────────────────────────────────────┘
```

### 3.2 Component responsibilities

| Component | Crate | Responsibility | New/changed |
|---|---|---|---|
| Wait Manager | `oc-runtime` (`crates/oc-runtime/src/runtime/waits.rs`) | Per-session `WaitManager` registry of foreground/detached waits; `WaitHandle`, `Runtime::waits_snapshot`, atomic first-wins transitions, detach channels; shell/job and subagent hooks; ephemeral `session.wait.updated`. | Shipped (P0-2) |
| Secret guard | `oc-tools` | Path/token-aware protected-artifact detection, operand positions only (`crates/oc-tools/src/sandbox/{protection.rs,guard.rs,operands/}`). | Rewritten (P0-1, shipped) |
| Shell classifier | `oc-tools` + `oc-runtime` | Shared wrapper stripping + verification classification + repo root inference + snapshot hash. | Shipped (P0-3) |
| Verification ledger | `oc-store` + `oc-runtime` | Migration `0019`: `verification_record`, `verify_nudge`, `mission_checkpoint`, `mutation_record`; event-sourced projections; derived unverified state. | Shipped (P0-3) |
| Liveness/repair | `oc-runtime` + `oc-observer` | Throttled progress heartbeats; `FlightStrip.last_progress_ms`; non-destructive `RepairKind` ladder; checkpoint-before-destructive. | Shipped (P0-4) |
| Capability/PDP | `oc-tools` (parse) + `oc-runtime` (decision) | Structured `PolicyDenial` (`metadata.policy`, durable `policy.denied`), core capability preservation, mission capability profile, single PDP, computed tool lists, delegation. | P0-5 + P1 broker shipped (`oc-runtime/src/capability/**`, `oc-tools/src/capability*`) |
| Mission Ledger | `oc-store` + `oc-runtime` | Migration `0020`: mission, event, plan node, delivery; 0019 checkpoint/mutation/verification reused; event-sourced projections; checkpoints; kill -9 recovery/resume. | Shipped (P1; `oc-store/src/mission/**`, `oc-runtime/src/mission/**`, `recover/**`) |
| Async verification | `oc-runtime` + `oc-jobs` + `oc-config` | `.escape-agent/workspace.json` recipe loader, recipe scheduling/coalescing, job watch/metadata, ledger statuses, nudge suppression, boot reattach. | Shipped (P1; `turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`) |
| Continuity | `oc-runtime` | Mission-aware step extension, typed compaction state block, durable same-model retry with persisted attempts. | Shipped (P1; `turn/budget/mission.rs`, `turn/compaction/mission_state.rs`, `reliability/retry.rs`) |
| Workspace manifest | `oc-config` | `.escape-agent/workspace.json` parse/validate/discover; repos, recipes, protected/live paths, services, budgets. | Target (P2; recipe subset shipped P1) |
| Safe deploy | `oc-jobs` + `oc-runtime` + `oc-store` | `JobKind::Deploy` phases, `deploy_run`, atomic swap, health gate, rollback, kill -9 recovery. | Target (P2) |
| Session Audit | `oc-server` + `oc-runtime` | On-demand bounded report from indexed durable tables; thresholds; UI panel. | Target (P2) |
| Fault suite | `oc-server` tests + `oc-testkit` | Offline fault-injection + anonymized incident replay fixtures. | Target (P2) |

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
| Wire types, ids, payloads | `oc-types` | `src/id.rs`, `src/payload/*`, `src/message/*` |
| Migrations, repos | `oc-store` | `src/schema/mod.rs`, `src/schema/extensions.rs` (0019/0020 shipped), `src/verification.rs`, `src/mission/**`, `src/event/project_mission.rs`; P2 target `src/deploy.rs` |
| Manifest, permissions context | `oc-config` | `src/workspace.rs` (P1 recipe loader shipped; full P2 manifest target), `src/permissions.rs`, `src/agents/*` |
| Sandbox/parser/PDP parse/code_intel | `oc-tools` | `src/sandbox/*`, `src/shell_parse.rs`, `src/code_map/radar/*`, `src/capability*` (shipped P1) |
| WaitManager, verification, liveness, repair, ledger coordinator | `oc-runtime` | `src/runtime/{waits,liveness,checkpoint}.rs`, `src/turn/verify/*`, `src/observer/*`, `src/mission/**`, `src/capability/**`, `src/recover/**` |
| Observer strip/liveness/verdict | `oc-observer` | `src/registry/strip.rs`, `src/verdict/mod.rs`, `src/engine/*` |
| Jobs/deploy | `oc-jobs`, `oc-runtime/src/job` | `src/service/*`, `src/deploy.rs` |
| Routes, SSE, audit | `oc-server` | `src/data/session/*`, new `src/data/mission.rs`, `workspace.rs`, `audit.rs`, `src/observer_host/*` |
| UI | `ui/vendor/opencode/packages/app` | `src/session/requests/*`, `composer/*`, `session/agent-panels/*` |

## 4. P0 — Correctness and orchestration foundations

P0 is five independent fixes that remove the incident's direct causes. They
shipped across Wave B commits `4501e7b`..`fa9d04a` (P0-1/P0-4a, line-budget
refactor `f0aa26c`, P0-4b/P0-3/P0-5/P0-2), each with its own acceptance tests.

### 4.1 Sandbox secret guard is path/token-aware (P0-1 — shipped)

**Pre-P0 behavior (historical defect, fixed in Wave B).** `crates/oc-tools/src/sandbox/protection.rs` had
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
Implemented in `crates/oc-tools/src/sandbox/{protection.rs,guard.rs,operands/{mod,lexer,scan,search,network}.rs}`:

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
  corpus lives in `crates/oc-tools/src/sandbox/{protection.rs,tests.rs}` and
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

**Tests (P0-1 — shipped).** Unit corpus in `oc-tools` (`protection.rs` tests + sandbox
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
(`oc-runtime/src/runtime/actor.rs:12-35`) is reset before every inbox item
(`drain`, 236-262); `request_background` (`runtime/lifecycle.rs:65-86`) sets it
only when running; `take_background_request` is dead code;
`clear_background_request` is called from tool-step end and settle paths. Only
the subagent wait reads it (`crates/oc-runtime/src/subagent/wait/child.rs:214-218`). Foreground shell
`ShellJobTool::await_job` (`job/shell_tool.rs:193-237`) blocks on
`jobs.wait(job_id, timeout)` and on timeout unsubscribes (which cancels the job
when the session is the last party); it never detaches. The route
`POST /api/session/{sid}/background` always answers `204` and discards the
returned bool. UI `background.ts:33-185` scans assistant messages for running
tool parts to derive blocking and `model.ts:126-156` disables the button on
child/worker sessions.

**Shipped behavior (Wave B, P0-2 — `fa9d04a` runtime/server, `c97de50` UI).**

`crates/oc-runtime/src/runtime/waits.rs` implements the in-memory per-session
`WaitManager` (`WaitRecord`, per-wait `tokio::sync::watch` detach channel, terminal
removal, `WaitHandle` drop guard cancelling active waits with reason `"dropped"`).
Public/crate APIs: `Runtime::waits_snapshot(session_id) -> Vec<WaitInfo>` (public;
active `foreground`/`detached` waits in creation order), crate
`Runtime::register_wait`, `WaitHandle::{id, is_detached, detached, settle,
settle_if_foreground}`, and the
`Runtime::request_background(session_id) -> Result<bool, RuntimeError>` shim
(`crates/oc-runtime/src/runtime/lifecycle.rs`) delegating to the manager and
returning `true` iff at least one backgroundable foreground wait detached.
`ActorHandle.background`, `take_background_request`, `clear_background_request`
and `has_background_request` are removed. `GET /api/session/{sid}/waits` is
served by `crates/oc-server/src/data/session/waits.rs` (`200 {"waits":[...]}`,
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
  `{sessionID, status:"running"}` for subagent.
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
(`oc-runtime/src/mission/waits.rs`) and checkpoints include `activeWaits`.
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
radar whose root is `turn.directory` (`oc-tools/src/code_map/radar/mod.rs:104-175`),
which can be `/root` for a repo in a subdirectory.

**Shipped behavior (Wave B, P0-3 — commit `1483192`; `0019_verification_ledger`
from `4501e7b`).** Modules live in `crates/oc-runtime/src/turn/verify/`:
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
`crates/oc-tools/src/code_map/radar/mod.rs` resolves `/root` cwd to the nearest
repo marker and filters radar suggestions to that repo root/files.

**Behavior (specified in Wave A; shipped in Wave B).**

#### 4.3.1 Shared classification

Extend the shared shell parser/tokenizer (single implementation in `oc-tools`,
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
  shipped; full manifest remains P2 target).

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
(`crates/oc-observer/src/registry/strip.rs:193-196`) was overdue when monotonic
elapsed since start ≥ `intervene_s`. The observer's `last_activity_ms`
(`crates/oc-observer/src/engine/run.rs:27-90,256`) updated only on observe
start/settle, host flags and model-call admission; it was blind to streaming
deltas, tool stdout, job log writes and sub-child steps. The verdict ladder
jumped from inspection to destructive repairs (`cancel_tool`, `restart_subagent`,
`compact_context`), and `crates/oc-runtime/src/observer/repair.rs` refused
`retry_tool` with "not wired into runtime yet".

**Shipped behavior (Wave B, P0-4 — `628d3a8` observer, `0b81db5` runtime).**

Observer side (`crates/oc-observer`):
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

Runtime side (`crates/oc-runtime`):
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
  `oc-runtime`) before acting. Checkpoint write failure (fault seam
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
`ComplexFlag::restricts_root_tools()` (`oc-config/src/flags.rs`), which strips
`read, write, edit, patch, symbol_edit, glob, grep, code_intel, code_map, shell,
job, lane` from the primary root in `session/instructions.rs:7-27`,
`session/refresh.rs:208-222`, `compaction/inbox.rs:312-331`,
`pressure.rs:52-76`, the execution guard
`turn/tools/run/execution.rs:47-66` (`ComplexModePolicyError`), the ACP hook
(`oc-server/src/data/antigravity_acp/turn_hook/hook.rs:118-124`) and the MCP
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
  documented on `push_shell_search_denies` in `crates/oc-config/src/agents/mod.rs`;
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
  is shipped in the P1 broker (`capability/denial.rs`); `live_path_protected`
  remains a reserved P2 code.
- MCP bridge (`turn/mcp_bridge.rs`) normalizes secret/complex/auth/shell-guard
  denials to `ToolError` with suffixed message + `metadata.policy` and emits
  `policy.denied`; direct tools (`shell/job/lane`) stay exposed at L4 when
  `directTools=true`. ACP parity: `AcpSessionPolicy.restrict_direct_tools=false`
  (`crates/oc-server/src/data/antigravity_acp/turn_hook/hook.rs`; type in
  `crates/oc-antigravity/src/acp/manager/types.rs`) removes the blanket direct
  block; the server ACP hook (`crates/oc-server/src/data/antigravity_acp/turn_hook/permissions.rs`)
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
`push_shell_search_denies` in `oc-config/src/agents/mod.rs:203-211`) are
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
// oc-types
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
| `live_path_protected` | P2: manifest live/protected path | `{kind:"tool", tool:"job", description:"Use Safe deploy (job deploy)."}` |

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
continuity is mission-aware. Shipped details below are normative; P2 (§6)
remains design target.

### 5.1 Mission/Work Ledger

**Shipped (Wave C, `bf21f8a` + `00e41f3` + `423510c`).** Migration
`0020_mission_ledger` (`crates/oc-store/src/schema/extensions.rs`,
`MISSION_LEDGER`; `column_guard: None`) creates `mission`, `mission_event`,
`mission_plan_node`, `policy_denied`, `mission_delivery`; the `0019` tables
`mission_checkpoint`, `mutation_record` and `verification_record` are reused
as-is. Store service
`crates/oc-store/src/mission/{mod,types,repo,events,plan,audit}.rs` exports
`MissionRow`, `NewMission`, `MissionUpdate`, `MissionEventRow`,
`NewMissionEvent`, `PlanNodeRow`, `NewPlanNode`, `PolicyDeniedRow`,
`MissionDeliveryRow` and `create_mission`, `get_mission`, `active_mission`,
`latest_mission`, `update_mission`, `append_mission_event`, `mission_events`,
`upsert_plan_node`, `set_plan_node_status`, `list_plan_nodes`,
`insert_policy_denied`, `list_policy_denied`, `claim_delivery`,
`list_deliveries`, `count_delivery_prefix` (literal prefix). Projections live in
`crates/oc-store/src/event/project_mission.rs` in the event transaction:
mission resolution uses payload `missionID` else the active mission for the
session root; resolved mission events mirror into `mission_event` (same event
id, dense seq, duplicate id ignored); `verification.queued`/`.started` upsert
`verification_record` rows (`status` `queued`/`running`, source `recipe`,
preserving existing command); `policy.denied` inserts the `policy_denied` audit
row; `mutation.recorded`, `checkpoint.created` and `verification.nudge` resolve
and mirror the mission.

Runtime service
`crates/oc-runtime/src/mission/{mod,lifecycle,events,plan,waits,checkpoint_state,mutation}.rs`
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
(`UNIQUE(mission_id, seq)`). Typed kind list (all shipped P1 except
`deploy.phase`, which is P2 target):

```
mission.created              mission.status.changed        mission.goal.updated
mission.constraints.updated  mission.capability.updated    mission.capability.delegated
mission.budget.updated       plan.node.upserted            plan.node.status.changed
checkpoint.created           mutation.recorded             verification.queued
verification.started         verification.recorded         verification.nudge
policy.denied                wait.registered               wait.detached
wait.settled                 wait.background_requested     deploy.phase
```

Each kind has a typed payload in `oc-types` with `impl_event_payload!`.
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
- explicit `POST /api/session/{sid}/mission/checkpoint` (`manual`);
- deploy phases (P2 target).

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
`oc-server/tests/http/mission_{routes,errors}.rs`.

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
`crates/oc-cli/tests/detached_shell_notification.rs`
(`foreground_shell_detach_delivers_durable_job_completed_notice_once`,
`foreground_shell_normal_completion_skips_job_completed_notice`).

#### 5.1.5 HTTP/API (P1 — shipped)

Shipped in `crates/oc-server/src/data/session/mission.rs` (wired in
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

**Tests (P1 ledger — shipped).** `oc-store/tests/store/mission_ledger.rs`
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
`oc-runtime/src/capability/{types,profile,pdp,rules,plan,target,denial,parse,delegation,acp,tools}.rs`
plus shared parse helpers `crates/oc-tools/src/capability*` (`capability.rs` +
`capability/{paths,lexer,invocations,shaper,git,targets}.rs`). Public
`Runtime::effective_capability_profile(session) ->
Result<EffectiveCapabilityProfile>` and
`effective_capability_profile_for_agent(session, Option<agent>)`;
`EffectiveCapabilityProfile { session_id, root_session_id, mission_id?, base,
layers: Vec<CapabilityDelegationLayer>, grants, protected_paths, has_mission,
is_primary }`.

#### 5.2.1 Vocabulary

```rust
// oc-types (shipped P1, exported at crate root)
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
- Deploy is always denied `capability_not_in_profile` with source
  `capability_profile` and delegate-organizer alternative; the message states
  deploy requires a configured workspace manifest service (P2 manifest absent).
  Network is profile-gated plus existing permission rules. `protectedPaths` deny
  `capability_not_in_profile` naming the protected path; `live_path_protected`
  awaits the P2 manifest/deploy work.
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

Inputs and parsing (`oc-tools::capability`, `capability/parse.rs`): shell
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
`oc-tools/src/capability` unit tests, ACP hook tests
(`oc-server/tests/antigravity_acp_chat`, `data::antigravity_acp::turn_hook`) and
the existing permission/config suites.

### 5.3 Async verification pipeline and recipes

**Shipped (Wave C, `f79e716` + `bf21f8a` payloads).**
`oc_config::load_workspace_recipes(start) -> Result<WorkspaceRecipes, WorkspaceError>`
(`crates/oc-config/src/workspace.rs`)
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
else the top-level fallback; `recipes_for_repo_id`; `is_empty()`. **Only the
recipe subset of `.escape-agent/workspace.json` ships in P1; protected/live
paths, services and budgets remain P2 target.**

`oc-jobs` additions (`crates/oc-jobs/src/service/{watch.rs,metadata.rs,enqueue.rs}`):
`JobService::watch(id) -> Result<JobWatch, JobError>` (`JobWatch::{current,
snapshot, changed}` follows `Merged { target_id }` chains, cycle-capped;
`changed()` returns `None` when the entry disappeared with no newer snapshot),
`set_metadata(id, Value) -> Job` (follows merged target, updates
`job.metadata`, emits `events.changed` persisted by the host bridge and
survives restore), and `enqueue_with_metadata(lane, NewJob, Value) ->
EnqueueResult` (atomically attaches metadata at insert). Tests
`crates/oc-jobs/tests/watch_metadata.rs` (`metadata_attach_watch_and_restore`,
`watch_follows_merged_target_and_metadata_follows_target`,
`metadata_value_is_opaque`).

#### 5.3.1 Recipe shape

```rust
// oc-types (shipped P1; exported at crate root)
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
top-level `verification`. The P1 loader accepts `version`, `repos[].{id,root?,
verification}`, top-level `verification` and ignores unknown full-manifest keys;
the rest of the manifest (Section 6.1) is P2 target.

```jsonc
{
  "version": 1,
  "repos": [
    {
      "id": "escape",
      "root": ".",
      "verification": [
        { "id": "verify-unit", "command": "cargo test -p oc-runtime", "scope": "root",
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
`crates/oc-runtime/src/turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`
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

**Tests (P1 async — shipped).** `oc-config/tests/workspace_recipes.rs`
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
`oc-jobs/tests/watch_metadata.rs` above.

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

### 6.1 Workspace manifest

The canonical optional file is `.escape-agent/workspace.json` (JSON/JSONC via
the existing config loader), discovered from the session/project root. When
absent, defaults apply and nothing changes. Validation rejects duplicate ids,
paths outside allowed roots, invalid globs, dangling service/repo references
and cyclic `depends_on`.

```jsonc
{
  // schema version (required, must be 1)
  "version": 1,
  "repos": [
    {
      "id": "escape",
      "root": ".",                     // relative to manifest dir or absolute
      "languages": ["rust"],
      "verification": [
        { "id": "verify-unit", "command": "cargo test --workspace", "scope": "root" }
      ],
      "protectedPaths": ["docs/secrets/**"],
      "services": ["api"]
    },
    {
      "id": "web",
      "root": "../web",
      "verification": [
        { "id": "web-build", "command": "bun run build", "cwd": "../web" }
      ]
    }
  ],
  "protectedPaths": ["**/*.pem"],
  "livePaths": ["var/lib/escape/escape.sqlite", "var/lib/escape/escape.sqlite-wal",
                "var/lib/escape/escape.sqlite-shm", "web/dist/**"],
  "services": [
    {
      "id": "api",
      "repoID": "escape",
      "livePath": "var/lib/escape",
      "artifactPath": "target/release/escape",
      "health": { "command": "curl -fsS http://127.0.0.1:4096/api/info", "timeoutMs": 5000, "retries": 5 },
      "restart": { "stop": "systemctl stop escape", "start": "systemctl start escape" }
    }
  ],
  "budgets": {
    "diskMinFreeGb": 5,
    "ramMinFreeMb": 512,
    "maxParallelHeavyJobs": 2,
    "maxParallelCargoTargets": 1,
    "targetDir": "/root/escape-agent/target"
  }
}
```

Field summary:

| Field | Meaning |
|---|---|
| `version` | Must be `1`. |
| `repos[].{id,root,languages?,verification,protectedPaths?,services?}` | Multi-repo roots; maps file/workdir paths to a repo id. `verification` holds recipes (Section 5.3). |
| `protectedPaths` (top-level + per repo) | Globs protected from ordinary tool writes; feed PDP and audit. |
| `livePaths` | Globs for live service databases/artifacts/web dist that only a deploy job may modify. |
| `services[].{id,repoID,livePath,artifactPath?,health?,restart?,stop?,start?}` | Service definition for deploy and health gates. |
| `budgets.{diskMinFreeGb?,ramMinFreeMb?,maxParallelHeavyJobs?,maxParallelCargoTargets?,targetDir?}` | Preflight and concurrency budgets. |

HTTP: `GET /api/workspace` → `200` effective manifest summary (optional fields
omitted) or an empty default envelope when no manifest exists; `404` is not
used for "absent" (an absent manifest is a valid empty workspace). Config-driven
protected/live paths feed the PDP (`live_path_protected`), job preflight,
verification scope, deploy and audit.

### 6.2 Safe deploy `JobKind::Deploy`

#### 6.2.1 Job kind, tool and HTTP

- Add `JobKind::Deploy` serialized as `"deploy"`; every exhaustive match over
  `JobKind` is updated. The job tool gains an optional `deploy` action.
- HTTP: `POST /api/job/deploy` body:

  ```json
  {"serviceID":"api","repoID":"escape","recipeID":"verify-unit","artifactPath":"target/release/escape","targetPath":"var/lib/escape/escape","version":"0.6.0","dryRun":false}
  ```

  (all fields except `serviceID` optional, omitted when absent). Response:
  `200`/`201` `{ "job": {...}, "subscribed": true }`. `404` for an unknown
  service/repo or session; `409` when the service is invalid, not configured, or
  has no live path / deploy recipe.
- Durable table `deploy_run(id job_ PK, service_id, repo_id, artifact_path,
  target_path, artifact_digest, previous_target_path?, rollback_path?, phase,
  error?, created, updated)` plus ledger event `deploy.phase` and ephemeral SSE
  event `job.deploy.phase` v1
  `{ "jobID": "job_...", "serviceID": "api", "phase": "staging" }` (with optional
  `error` on failure). The phase is persisted before and after each transition.

#### 6.2.2 Phases

```
pending -> staging -> staged -> swapping -> restarting? -> verifying -> succeeded
               |          |           |            |             |
               v          v           v            v             v
             failed    failed    rolling_back <- rolling_back  rolling_back
                                  -> rolled_back (job failed)
                                  -> rollback_failed (critical error)
```

| Phase | Action |
|---|---|
| `pending` | Job accepted, preflight checks (service configured, budgets `diskMinFreeGb`/`ramMinFreeMb`, target/live resolvable). |
| `staging` | Isolated staging directory + build via the configured recipe (or copy of `artifactPath`); live paths untouched. |
| `staged` | Artifact checksum/size/version validation (`artifact_digest` recorded). |
| `swapping` | Atomic same-filesystem rename or symlink swap; backup of previous target captured (`previous_target_path`, `rollback_path`); fsync; phase persisted synchronously before and after. |
| `restarting?` | Optional service stop/start hooks from the manifest. |
| `verifying` | Health gate (URL or command with retries/timeout) plus optional post-deploy verification recipe. |
| `succeeded` | Done; prior backup retained per retention policy. |
| `rolling_back` | Restore backup atomically; restart if needed. |
| `rolled_back` | Job failed; message includes the failing phase and reason. |
| `rollback_failed` | Critical error surfaced in job message and audit. |

Failures in `staging`/`staged` go to `failed` with the live path untouched.
Failures in `swapping`/`restarting`/`verifying` go to `rolling_back` then
`rolled_back`.

#### 6.2.3 Protections

- Only a deploy job may write live paths. Ordinary tools/shell (including
  `shell`, `write`, `edit`, `patch`, `symbol_edit`, jobs and subagents) deny
  manifest live/protected paths with `reasonCode: "live_path_protected"` and the
  `job` deploy alternative.
- Never touch the live SQLite DB/WAL/SHM in staging/swap/verify: rollback and
  validation use a temp copy only; the protected list includes `*.db`,
  `*.db-wal`, `*.db-shm` and the manifest `livePaths`.
- Web dist is staged as a sibling directory and swapped atomically.
- Preflight disk/RAM budgets can refuse the job before staging (`409` or failed
  job with a budget message; no partial swap).
- Kill -9 between phases uses the persisted `deploy_run` row + backup marker to
  finish or roll back idempotently on boot. Progress notifications use the
  existing `notify_on_finish` delivery.

**Tests (P2 deploy).** Staged failure leaves live untouched; health failure
rolls back; crash before/after swap recovers; live DB/WAL untouched; protected
path denial for normal tools; deploy SSE/events/ledger phases; budget preflight
refusal.

### 6.3 Session Audit and self-diagnostics

HTTP: `GET /api/session/{sid}/audit?scope=tree|session&since=<epoch_ms>` → `200`
`SessionAuditReport` computed on demand from durable indexed tables with bounded
queries (no full-history scan). `404` when session is missing. Optional `since`
filters `created >= since`.

```rust
pub struct SessionAuditReport {
    #[serde(rename = "sessionID")] session_id: String,
    scope: String,                      // "tree" | "session"
    generated: i64,
    policy: PolicyAudit,                // denials, byReason: map<code,count>, recent[]
    verify: VerifyAudit,                // nudges, loops, unverified[], recent[]
    background: BackgroundAudit,        // requests, noopRequests, detachedWaits, foregroundWaits
    observer: ObserverAudit,            // cancellations, repairs{notify,steer,requeue,checkpoint,cancelTool,restartSubagent,interrupt}, checkpoints
    jobs: JobAudit,                     // queued, running, failed, succeeded, lockWaitMs{total,max,p95}, longestWait?
    usage: UsageAudit,                  // steps{total,perSession,extensions,limitHits}, tokens{input,output,bySession}, context{compactions,peakTokens}
    resources: ResourceAudit,           // diskFreeBytes?, ramAvailableBytes?, activeTargetDirs?[]
    warnings: Vec<AuditWarning>,        // {code,severity,message,count?}
}
```

Example (abridged):

```jsonc
{
  "sessionID": "ses_...",
  "scope": "tree",
  "generated": 1760000000000,
  "policy": {
    "denials": 25,
    "byReason": { "shell_search_builtin_deny": 9, "complex_side_effect_denied": 6, "permission_rule_denied": 10 },
    "recent": [
      { "reasonCode": "shell_search_builtin_deny", "action": "process.exec", "resource": "rg foo",
        "tool": "shell", "alternative": { "kind": "tool", "tool": "code_intel" }, "created": 1760000000100 }
    ]
  },
  "verify": { "nudges": 2, "loops": 0, "unverified": [], "recent": [] },
  "background": { "requests": 3, "noopRequests": 0, "detachedWaits": 1, "foregroundWaits": 0 },
  "observer": { "cancellations": 0,
    "repairs": { "notify": 1, "steer": 1, "requeue": 0, "checkpoint": 1,
                 "cancelTool": 0, "restartSubagent": 0, "interrupt": 0 },
    "checkpoints": 4 },
  "jobs": { "queued": 0, "running": 0, "failed": 1, "succeeded": 5,
            "lockWaitMs": { "total": 120000, "max": 60000, "p95": 60000 },
            "longestWait": { "jobID": "job_...", "lane": "cargo:...", "waitedMs": 60000 } },
  "usage": { "steps": { "total": 180, "perSession": { "ses_...": 120 }, "extensions": 2, "limitHits": 0 },
             "tokens": { "input": 1370000, "output": 42000, "bySession": { "ses_...": 900000 } },
             "context": { "compactions": 3, "peakTokens": 142000 } },
  "resources": { "diskFreeBytes": 96636764160, "ramAvailableBytes": 4294967296 },
  "warnings": [
    { "code": "policy_denials_duplicate_pattern", "severity": "warn",
      "message": "9 denials share reason shell_search_builtin_deny", "count": 9 }
  ]
}
```

Default threshold warnings (all configurable):

| Warning code | Trigger |
|---|---|
| `verify_nudge_loop` | blocker cap hit or repeated nudges for the same snapshot |
| `background_noop` | any no-op background request |
| `observer_cancellations` | any observer cancellation (`> 0`) |
| `policy_denial_pattern` | duplicate policy denial pattern (same reason/tool) |
| `job_lock_wait` | job lock wait > 60 s |
| `resources_low` | disk/RAM below manifest budget |
| `unverified_changes` | unverified files remain |
| `step_limit_hits` | step-limit hits `> 0` |

Data sources: `policy_denied`, `verification_record`, `verify_nudge`,
`wait.*`/ledger events, `observer_repair` + observations, `job` queue timestamps
(`queued -> started`), durable usage/turn stats events, manifest budgets and
sampled OS resource APIs (no `unsafe`). The server bounds each query and keeps
response sizes within the SSE/HTTP budgets.

UI: a **Session Audit** panel/dialog reachable from the session menu/tab; fetches
on open and refresh; deterministic sections: policy denials with reason
codes/alternatives, verification/unverified, background/waits, observer
repairs/cancellations, jobs lock waits, steps/tokens/context, resources, and a
warning banner. Unknown fields are ignored; no new dependencies.

### 6.4 Fault-injection and replay tests

A dedicated offline suite (`crates/oc-server/tests/fault_injection.rs` or
module directory) plus `oc-testkit` helpers (temp dirs/SQLite, `FakeProvider`,
fake services/health commands, no network/keys). Required scenarios:

1. **Session scenario** — structured denial -> capability preserved with
   alternative -> Wait Manager shell detach -> wrapped verification -> observer
   progress-aware ladder -> mission completion.
2. **Kill -9 mid-mission** (real SIGKILL or `Harness`/`ServerHarness::restart`)
   — ledger, checkpoint, verification, inbox, queued job and retry attempt
   survive; side effects exactly once.
3. **Provider 429/503** — in-step rotation + durable retry + restart during
   backoff; same model, no fallback, no duplicate schedule.
4. **Step limit** — auto-extension on progress, then hard-cap checkpoint and
   continuation recovery.
5. **Compaction** — preserves typed mission state and emits exactly one
   `started -> ended|failed` pair.
6. **Timeout/detach race** — detach wins, job continues; observer silent-tool
   escalates non-destructively; a progressing build is not cancelled.
7. **Deploy fault** — staged rollback and crash before/after swap.
8. **Anonymized incident replay fixture** — JSONL under
   `crates/oc-testkit/fixtures/mission-runtime/` matching the incident shape
   (policy denials, no-op background requests, verify nudges, observer
   cancellations). Replay through the audit/fold asserts 0 capability loss, 0
   no-op detach, and progressing tools not cancelled. If the raw transcript is
   unavailable, a schema-faithful anonymized fixture is constructed; that fact is
   recorded with the fixture.

## 7. Data model and migrations

### 7.1 Conventions and migration discipline

- Migrations are embedded `&str` entries in `oc-store/src/schema/mod.rs:28-119`
  with `Migration { id, sql, column_guard }`; each runs in its own transaction
  and its checksum is verified. `0001_wire` and every prior migration are
  immutable; checksum mismatch refuses to start.
- Current head is `0020_mission_ledger`; `0019` and `0020` are shipped and
  `0021_deploy_audit` remains a P2 target:
  - `0019_verification_ledger` (shipped) — `verification_record`, `verify_nudge`,
    `mission_checkpoint`, `mutation_record` + event projections.
  - `0020_mission_ledger` (shipped, `bf21f8a`) — `mission`, `mission_event`,
    `mission_plan_node`, `policy_denied`, `mission_delivery`; reuses the
    existing `verification_record.mission_id` (already in 0019) and reuses
    `mission_checkpoint`/`mutation_record` as-is (`column_guard: None`); P1
    runtime/projections populate their `mission_id` with resolved `mis_...` ids
    (P0 session-id fallback retained when no active mission exists).
  - `0021_deploy_audit` (P2 target) — `deploy_run` + audit support indexes.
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

Projections in `crates/oc-store/src/event/project.rs` dispatch to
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
`crates/oc-store/src/verification.rs` (`VerificationRecordRow`,
`MutationRecordRow`, `StoredCheckpoint`; `list_verifications`, `nudge_count`,
`bump_nudge`, `list_mutations`, `insert_checkpoint`, `latest_checkpoint`,
`checkpoints_for_session`; list caps ≤ 500; duplicate checkpoint id → `Conflict`).

### 7.3 `0020_mission_ledger` (P1 — shipped, `bf21f8a`)

Shipped in `crates/oc-store/src/schema/extensions.rs` (`MISSION_LEDGER`) with
`column_guard: None`: creates `mission`, `mission_event`, `mission_plan_node`,
`policy_denied` and `mission_delivery` with the indexes below and reuses the
`0019` tables `mission_checkpoint`, `mutation_record` and
`verification_record` (no table/index recreated). Migration tests
`oc-store/tests/store/mission_ledger_migrations.rs` cover fresh 0020 and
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
  trigger TEXT NOT NULL,            -- turn.settle|step_limit|observer.repair|compaction|recovery|status|deploy|manual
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

- `verification` (P0 — shipped, `crates/oc-store/src/verification.rs`):
  `list_verifications(repo_root?, snapshot_hash?, session_id?, limit)`,
  `nudge_count`, `bump_nudge` (absolute upsert preserving `first_at`),
  `list_mutations(repo_root, limit)`, `insert_checkpoint`,
  `latest_checkpoint(mission_id)`, `checkpoints_for_session(session_id, limit)`.
  Derived unverified state is computed in `oc-runtime`
  (`turn/verify/derive.rs::derived_unverified_states`).
- `mission` (P1 — shipped, `crates/oc-store/src/mission/{mod,types,repo,events,plan,audit}.rs`):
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
  live in `crates/oc-store/src/event/project_mission.rs`.
- `deploy` (P2 target): `save_deploy_run`, `get_deploy_run`,
  `update_deploy_phase`, `open_deploy_runs`.

### 7.4 `0021_deploy_audit` (P2)

```sql
CREATE TABLE deploy_run (
  id TEXT PRIMARY KEY,              -- job_... (the deploy job id)
  service_id TEXT NOT NULL,
  repo_id TEXT NOT NULL,
  artifact_path TEXT NOT NULL,
  target_path TEXT NOT NULL,
  artifact_digest TEXT NOT NULL,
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
CREATE INDEX IF NOT EXISTS job_audit_lane_queued ON job(lane, queued_ms, started_ms);
CREATE INDEX IF NOT EXISTS event_session_kind_created ON event(aggregate_id, kind, created);
```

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
(`oc-types`); P0 emits `passed|failed|timeout|cancelled`. `MissionStatus`,
`PlanNodeStatus`, `CapabilityAction`, `CapabilityGrant`, `CapabilityProfile`,
`VerificationRecipe`/`RecipeScope` and `DEFAULT_RECIPE_TIMEOUT_MS` are shipped P1
types; `DeployPhase` is a P2 design target.

## 8. Wire, HTTP and SSE contracts

All new response/event JSON follows repo conventions: camelCase, acronyms kept
(`sessionID`, `toolCallID`, `waitID`, `targetID`, `canBackground`, `repoRoot`,
`snapshotHash`, `recipeID`, `jobID`, `reasonCode`), optional fields omitted
(never `null`), epoch-ms timestamps, prefixed ids. Existing routes and payloads
stay unchanged unless explicitly listed as additive optional fields. **Status:**
P0 and P1 rows below are shipped; P2 rows are design targets — not yet implemented.

### 8.1 New and extended HTTP routes

| Method & path | Phase | Request | Success | Errors |
|---|---|---|---|---|
| `POST /api/session/{sid}/background` | P0 (preserved, shipped) | no body | `204` empty (success or no-op) | `404` missing session, `503` runtime unavailable |
| `GET /api/session/{sid}/waits` | P0 (shipped; `data/session/waits.rs`) | — | `200 {"waits":[WaitInfo...]}` | `404`, `503` |
| `GET /api/session/{sid}/mission` | P1 (shipped; `data/session/mission.rs`) | — | `200 {mission, plan:{nodes}, unverified:[...], checkpoint?}`; child resolves root mission | `404 SessionNotFoundError` / `404 MissionNotFoundError` (with `sessionID`), `503 ServiceUnavailableError` |
| `POST /api/session/{sid}/mission/checkpoint` | P1 (shipped; `data/session/mission.rs`) | no body | `200 {"id":"chk_...","trigger":"manual","created":...}` | same `404`/`503` |
| `GET /api/workspace` | P2 (target) | — | `200` effective manifest summary (empty default when absent) | `500` invalid manifest (validation error envelope) |
| `POST /api/job/deploy` | P2 (target) | `{serviceID, repoID?, recipeID?, artifactPath?, targetPath?, version?, dryRun?}` | `200`/`201` `{job, subscribed}` | `404` unknown service/repo/session, `409` invalid/unconfigured/live, `503` jobs unavailable |
| `GET /api/session/{sid}/audit` | P2 (target) | `?scope=tree\|session&since=<epoch_ms>` | `200 SessionAuditReport` | `404` missing session, `503` runtime/store absent |

`WaitInfo` JSON example:

```json
{"id":"wait_01H...","sessionID":"ses_...","toolCallID":"call_...","kind":"shell","targetID":"job_...","canBackground":true,"status":"foreground","created":1760000000000}
```

Optional `detached`, `settled`, `reason` appear only when set. The shipped
`GET /waits` handler is `crates/oc-server/src/data/session/waits.rs` (reads
`Runtime::waits_snapshot`); `POST /background` stays in
`crates/oc-server/src/data/session/run.rs` and calls
`Runtime::request_background`. The shipped mission routes live in
`crates/oc-server/src/data/session/mission.rs` (`mission` and
`mission_checkpoint` handlers); both resolve the root mission for child
sessions, omit absent optional fields, and answer `MissionNotFoundError` (404
with `sessionID`) when no mission exists. `POST /mission/checkpoint` calls
`Runtime::mission_checkpoint(session, "manual", None)`.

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
| `job.deploy.phase` | ephemeral v1 | P2 (target) | `{jobID, serviceID, phase, error?}` |

P0 durable events (`verification.recorded`, `verification.nudge`,
`policy.denied`, `checkpoint.created`, `mutation.recorded`) commit to `event`
and project into `0019` tables in the same SQLite transaction; shipped P1 adds
durable `verification.queued`/`verification.started` rows and mirrors ledger
kinds into `mission_event`: `mission.*`/`plan.*` and `wait.*` are appended
directly by the runtime (`append_mission_event`; ledger-only `durable=false`
payloads), while `policy.denied`, `verification.*`, `checkpoint.created` and
`mutation.recorded` mirror from the store projection when a mission resolves.
`deploy.phase` remains P2 target. Ephemeral events (`session.wait.updated`,
`job.deploy.phase`) are not persisted and are not replayed; clients resync with
the corresponding GET route (`GET /waits` for waits).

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

### 8.4 Event payloads (`oc-types`)

All new payload structs implement `impl_event_payload!` with
`DURABLE`/`VERSION` matching the table above and live in
`crates/oc-types/src/payload/`. Shipped P0: `wait.rs` (`SessionWaitUpdated`),
`policy.rs` (`PolicyDenied`), `verification.rs` (`VerificationRecorded`,
`VerificationNudge`), `checkpoint.rs` (`CheckpointCreated`), `mutation.rs`
(`MutationRecorded`). Shipped P1 adds durable `verification.rs`
(`VerificationQueued`, `VerificationStarted`), ledger-only `durable=false`
`mission.rs` (`MissionCreated`, `MissionStatusChanged`, `MissionGoalUpdated`,
`MissionConstraintsUpdated`, `MissionCapabilityUpdated`,
`MissionCapabilityDelegated`, `MissionBudgetUpdated`), `plan.rs`
(`PlanNodeUpserted`, `PlanNodeStatusChanged`) and `wait.rs` additions
(`WaitRegistered`, `WaitDetached`, `WaitSettled`, `WaitBackgroundRequested`).
P2 target: `deploy.rs` (`job.deploy.phase`) and audit report types. Shipped
shared wire types exported at the crate root: `WaitInfo`, `PolicyDenial`,
`PolicyAlternative`, `VerifyScope`, `VerifyStatus`; P1 adds `CapabilityAction`,
`CapabilityGrant`, `CapabilityProfile`, `MissionStatus`, `PlanNodeStatus`,
`RecipeScope`, `VerificationRecipe`, `DEFAULT_RECIPE_TIMEOUT_MS`.

### 8.5 Errors

- Existing `StructuredError` wire shape is preserved. Denials keep
  `PermissionDeniedError`, `PolicyGuardError`, `ComplexModePolicyError` types
  (MCP/CLI may normalize) and add the structured `metadata.policy` plus the
  reason text in `message`.
- New routes use the standard error envelope with existing tags:
  `session_not_found`, `runtime_unavailable`, `service_unavailable`,
  `validation_error`. Shipped mission routes add `MissionNotFoundError` (`404`
  with `sessionID` when a session has no mission) and reuse
  `SessionNotFoundError` (`404`) / `ServiceUnavailableError` (`503`). No route
  returns an empty success for an unimplemented feature.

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

### 9.5 Deploy

See Section 6.2.2: `pending -> staging -> staged -> swapping -> restarting? ->
verifying -> succeeded`, with `failed` from `staging`/`staged` and
`rolling_back -> rolled_back|rollback_failed` from later phases.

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
  fields never renamed/narrowed. Wire sources updated deliberately in
  `../opencode/packages/client/src/promise/generated/types.ts` and
  `../opencode/packages/protocol/openapi.json` during the implementation wave.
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
  mission rows only appear for new work.

### 10.3 Client behavior

- Unknown events/fields stay inert in the UI reducer (`docs/13`); the waits
  fold ignores events for other sessions and resyncs on reconnect.
- Child/worker sessions gain the background control scoped to their own waits;
  root-level behavior is unchanged for callers that relied on it.

## 11. Rollout order

Implementation lands in waves with independent gates and no stubs. **P0 items
below are shipped in Wave B (commits `4501e7b`..`fa9d04a`); P1 items are
shipped in Wave C (`bf21f8a`..`4821bab`); P2 items remain design target — not
yet implemented.**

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
9. **P2 manifest (target)** — full `.escape-agent/workspace.json` (protected/live
   paths, services, budgets), `GET /api/workspace`, protected/live path feeds.
10. **P2 deploy (target)** — `JobKind::Deploy`, `deploy_run`, phases, rollback,
    kill -9.
11. **P2 audit + fault suite (target)** — `SessionAuditReport`, UI panel,
    `fault_injection` scenarios and anonymized fixture.
12. **Final gates** — `cargo fmt --all --check`, `cargo clippy --workspace
    --all-targets -- -D warnings`, `cargo test --workspace`; docs-to-shipped
    reconciliation; perf budgets.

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
| Compatibility break for existing routes | External clients fail | Preserve every existing route/event/field; additive optional fields only; wire sources updated deliberately; docs/17 marks P0+P1 interfaces shipped and P2 design target. |

## 13. Test plan and acceptance matrix

### 13.1 Test policy

All tests are offline and deterministic: temp dirs, temp SQLite, fake
provider/HTTP/LSP/MCP/SSE servers, no API keys. Bug fixes get a regression test
that fails before and passes after. HTTP scenario tests live in
`crates/oc-server/tests/http.rs` (or its harness) once a route exists. Runtime
tests use `Harness::{new, new_with_tools, new_with_setup, restart}`; server
fault tests use `ServerHarness` / the fault-injection module. UI tests are unit
(`bun test` with solid-jsx preload) and Playwright end-to-end where noted.

### 13.2 Acceptance criteria mapping

| Criterion | Acceptance requirement | Primary tests |
|---|---|---|
| **P0-1** Secret guard (landed) | Path/token-aware guard; allowed corpus (`opencode*`, `escape*`, `ls escape*`, `find . -name 'opencode*'`, `**/escape*`, regex DB name, prompt markers, heredoc prose); blocked exact protected paths/globs/quoted/escaped/symlink/redirection; structured `protected_artifact` denial; fail-before/pass-after regression. | `crates/oc-tools/src/sandbox/protection.rs` units (`exact_operands_match_protected_markers_only`, `workspace_names_and_prose_do_not_match`, `globs_match_only_protected_artifacts`, `symlink_to_protected_artifact_is_detected`); `sandbox/tests.rs` (`secret_guard_regression_allows_workspace_globs_patterns_and_prose` fail-before/pass-after, `secret_guard_blocks_exact_protected_paths_and_quoted_forms`, `secret_guard_shell_operands_block_file_positions_only`, `secret_guard_returns_structured_denials`, patch/symbol_edit/code_intel/glob/grep/webfetch/job policy tests); runtime `turn_core/tools.rs::secret_guard_denial_is_structured_emitted_once_and_persisted` + MCP bridge parity. |
| **P0-2** Wait Manager (landed) | Foreground shell detach returns promptly, job continues, durable tool-part metadata, completion notification via inbox; foreground subagent detach watcher handoff; parallel waits all detach; timeout vs detach race; idempotent repeated detach; idle/404/503/204 compat; child-session semantics; UI server-wait derivation + legacy fallback; no message-scan blocking; no `primary()` gate. | Runtime `crates/oc-runtime/src/runtime/waits.rs` unit tests; `tests/steer_live/detach/{request_background,background_delivery}.rs` (`foreground_shell_detach_returns_promptly_and_job_finishes_in_background`); `oc-server/tests/http/{waits,waits_events,waits_shell,waits_parallel,waits_support}.rs` (`idle_session_waits_and_background_contract`, `timeout_settles_wait_and_later_detach_is_a_noop`, `foreground_shell_detach_returns_promptly_and_completes_in_background`, `parallel_foreground_waits_all_detach_and_settle`, `child_session_background_only_detaches_its_own_wait`); `tests/runtime/detach.rs`, `tests/data/commands/session_routes.rs`; UI `src/session/requests/waits.test.ts`, `test-browser/{session-waits,session-request-model,session-background}.test.ts`. |
| **P0-3** Verification (landed) | Classification corpus (`flock`, `timeout`, `env`, `nice`, `bash -lc`, `sh -c`, `xargs`, scripts, pipeline); metadata override; repo root with `/root` cwd; snapshot stable/change; repo isolation; subtree evidence without root shell; unchanged code no nudge; blocker cap 2; radar scoped; durable ledger survives restart; `verify_on_stop` reads ledger not heuristics. | `oc-runtime/src/turn/verify/{tests,tests_classify,tests_ledger}.rs` (`classifies_wrapped_verification_commands`, `rejects_non_verification_commands`, `metadata_override_marks_verification_and_carries_scope`, `repo_root_never_falls_back_to_bare_root_home`, `snapshot_hash_is_stable_when_unchanged_and_changes_on_mutation`); `tests/runtime/turn_core/verify_ledger.rs` (`mutation_and_verification_ledger_survives_restart`, `unchanged_code_is_not_nudged_after_passing_verification`, `repository_scoping_isolates_repo_a_and_repo_b`, `nudge_cap_persists_across_restart`, `subtree_evidence_from_child_satisfies_root_without_root_shell`); `verify_ledger_meta.rs::root_cwd_verification_resolves_cd_repo_not_bare_root_home`; `verify_on_stop` suite; `oc-store/tests/store/verification_ledger_{migrations,projection,checkpoint_mutation}.rs`; `oc-tools --lib radar`. |
| **P0-4** Liveness/repair (landed) | Progressing tool survives past `intervene_s`; silent tool escalates notify→steer→requeue→checkpoint→cancel; checkpoint row exists before cancel/restart/compact; coordinator with active child refuses parent interrupt; no duplicate destructive repairs; `retry_tool` wired. | `oc-observer` unit tests (`registry::tests::{recent_progress_resets_the_overdue_window,a_silent_strip_becomes_overdue_at_intervene_s,note_progress_updates_matching_running_strips_only,legacy_serialized_strip_deserializes_without_last_progress}`, `verdict::tests::ladder_repair_kinds_parse_and_round_trip`) and `oc-observer/tests/engine/ladder.rs` (`destructive_first_is_rejected_even_after_the_hard_window`, `destructive_is_accepted_after_non_destructive_attempt_and_hard_window`, `coordinator_with_active_child_rejects_parent_cancel`, `progressing_strip_is_not_overdue_past_intervene_deadline`); runtime `tests/observer_repairs/{ladder,liveness}.rs` (`notify_steer_checkpoint_then_cancel_with_duplicate_suppression`, `checkpoint_failure_aborts_cancel_and_falls_back_to_notify`, `retry_tool_and_requeue_wire_idempotent_and_non_idempotent_tools`, `coordinator_with_active_child_refuses_parent_interrupt`, `checkpoint_rows_exist_before_restart_and_compact`, `model_delta_heartbeat_refreshes_the_running_strip_and_is_throttled`, `job_output_writes_refresh_the_owner_session_progress`). |
| **P0-5** Capability/denials (landed) | L4 root retains core tools, edit family denied with `complex_side_effect_denied` + delegate alternative; shell-search builtin denies retained for `explore`/`heavy` with allowed piped shapers; ACP/MCP parity; `policy.denied` event + `metadata.policy`; old permission tests updated. | `oc-config/tests/config/builtin_agents.rs`; `oc-runtime/src/turn/permissions/tests.rs`; `tests/runtime/turn_core/tools.rs` (`explore_builtin_shell_search_denial_is_structured_and_pipelines_allowed`, `explore_session_permission_override_can_allow_denied_shell_search`, `secret_guard_denial_is_structured_emitted_once_and_persisted`, `shell_guard_denial_is_structured_and_emits_policy_denied`, MCP bridge core/deny parity); `tests/runtime/subagents/flags_heavy.rs`; `tests/runtime/subagents/coordinator/spawn_policy.rs::organizer_denies_lane_queue_while_allowing_lane_status`; `oc-server/tests/antigravity_acp_chat/complex.rs`; `oc-server` hook `data::antigravity_acp::turn_hook`. |
| **P1 ledger** (landed) | Event-sourced mission/plan/checkpoint/mutation/verification/policy/wait projections; derived unverified from ledger; kill -9 recovery; inbox/job no loss; idempotent side effects; follow-up epoch `parent_mission_id`; `GET mission` + `POST checkpoint`; detached-shell notification bridge. | `oc-store/tests/store/mission_{ledger,ledger_events,ledger_migrations,plan,audit_delivery,event_mirror,verification_projection}.rs`; runtime `tests/runtime/mission_{lifecycle,plan,mirror,wait_ledger,recovery_resume,recovery_dedup,recovery_verification}.rs`; `oc-server/tests/http/mission_{routes,errors}.rs`; `oc-cli/tests/detached_shell_notification.rs`. |
| **P1 broker** (landed) | Profile computation root/child/worker, explicit delegation, survives restart; single PDP with AST/path rules; precedence; computed tool list; reason codes/alternatives/events/audit; core never denied; ACP/MCP parity. | `tests/runtime/capability_{profile,pdp,delegation}.rs` (`root_child_worker_profiles_delegation_and_restart_persistence`, `computed_tool_lists_follow_profile_and_preserve_primary_core`, `capability_denial_emits_once_with_metadata_and_audit_row`, `root_core_actions_survive_stripped_profiles_and_non_core_is_gated`, `profile_scoped_write_and_patch_gating_on_paths_and_network`, `primary_core_tools_survive_complex_l4_with_structured_mutation_denial`, `spawn_capabilities_*`); `oc-tools` capability units; ACP hook tests; existing permission suites. |
| **P1 async verification** (landed) | Recipe enqueue/coalesce/idempotency; queued/running/terminal events; status mapping; stale snapshot keeps newer unverified; async suppresses nudge; job restart/kill -9 persistence; per-repo routing. | `oc-config/tests/workspace_recipes.rs`; `oc-jobs/tests/watch_metadata.rs`; `tests/runtime/verify_async_{pipeline,snapshot,recipes,restart}.rs` (`enqueue_emits_queued_started_recorded_and_maps_success`, `duplicate_enqueue_is_idempotent_and_per_recipe_keys_coalesce`, `failed_and_cancelled_jobs_map_to_terminal_statuses`, `recipe_timeout_cancels_job_and_records_timeout`, `stale_snapshot_records_its_own_evidence_only`, `auto_enqueues_recipe_and_suppresses_nudge`, `pending_verification_suppresses_nudge_on_next_turn`, `per_repo_recipe_routing_enqueues_each_repo_recipe`, `sync_recipe_does_not_auto_enqueue_and_nudge_cap_applies`, `restart_reattaches_queued_verification_and_records_once`). |
| **P1 continuity** (landed) | Step extension on progress; hard-cap checkpoint + resume; replay no double grant; thrash stops; compaction preserves typed state + one started→ended pair; provider 429/503 durable same-model retry with restart mid-backoff. | `turn_core/mission_budget.rs`, `mission_budget_resume.rs`, `mission_compaction.rs` (`mission_extension_extends_mid_plan_on_progress`, `mission_extension_clamps_to_max_steps`, `mission_extension_does_not_override_thrashing_with_open_plan`, `restarted_turn_replays_mission_grants_without_double_grant`, `hard_cap_checkpoint_schedules_idempotent_continuation_and_resumes`, `step_limit_continuation_is_bounded_and_yields_visibly_at_the_cap`, `compaction_preserves_typed_mission_state_and_rehydrates_profile`); `reliability/durable_retry*.rs` (`restart_mid_backoff_resumes_same_model_without_duplicate`, `restart_preserves_attempt_count_and_backoff_escalation`, `interrupt_cancels_restored_pending_retry`, `progress_clears_retry_streak_and_next_failure_starts_at_attempt_one`, `explicit_retry_after_is_honored_and_resumes_same_model`, `backoff_schedule_and_max_attempts_are_preserved`, `consumed_restored_retry_job_is_cleaned_up_without_rehydration`). |
| **P2 manifest** (target) | `.escape-agent/workspace.json` parse/validate; multi-repo roots, recipes, protected/live paths, services, budgets; `GET /api/workspace`. | `oc-config` manifest unit tests (valid/invalid/cycle/duplicate); server workspace route test. |
| **P2 deploy** (target) | `JobKind::Deploy` phases; staged failure leaves live untouched; health failure rolls back; crash before/after swap recovery; live DB/WAL untouched; protected path denial for normal tools; deploy SSE/events/ledger phases; budget preflight refusal. | `oc-jobs` deploy tests; `oc-store` `deploy_run` tests; `oc-server` deploy HTTP/SSE scenario; fault scenario 7; kill -9 test. |
| **P2 audit** (target) | `GET /api/session/{sid}/audit` schema, scope tree/session, bounded queries; threshold warnings (nudge loop, background noop, observer cancellations, duplicate policy denial, job lock wait > 60 s, low disk/RAM, unverified, step-limit); UI panel renders sections and ignores unknown fields; 404 missing session. | `oc-server` audit route tests seeded from temp SQLite; UI unit test for deterministic rendering; Playwright smoke for panel. |
| **P2 fault/replay** (target) | Scenarios (1)–(8) in Section 6.4; anonymized fixture asserts 0 capability loss, 0 no-op detach, progressing tools not cancelled. | `crates/oc-server/tests/fault_injection.rs` (or module dir); `crates/oc-testkit/fixtures/mission-runtime/`; `oc-testkit` helpers. |
| **Gates** | `cargo fmt --all --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` green; docs-to-shipped reconciliation; perf budgets not regressed. | CI + final wave E gate; `oc-bench` idle-rss; `ui/perf/check-dist-budget.mjs`. |

### 13.3 Scenario-level assertions (fault suite, P2 target)

Wave B P0 and Wave C P1 matrix rows above are landed and covered by the cited
tests; the full fault-injection/replay suite scenarios in this subsection
remain P2 design-target acceptance (P1 behavior pieces are covered by the module
tests cited above; the full replay fixture arrives with P2).

1. **Session scenario**: denial returns reason+alternative and core tools remain
   listed; shell detach returns JSON `{background:true,...}` and the job
   completes via inbox; wrapped `flock ... cargo test` records a passed
   verification for the repo snapshot; observer ladder notifies/steers before
   any cancel; mission completes with checkpoint.
2. **Kill -9 mid-mission**: after restart the mission row/checkpoint/verification
   rows/inbox rows/queued job survive; exactly one recovery continuation exists
   per `(mission, checkpoint)`; no duplicated tool side effects.
3. **Provider 429/503**: same model is retried across keys and durable retry;
   restart during backoff resumes same model with remaining attempts; no
   fallback attempt appears in events.
4. **Step limit**: progress extends up to the mission cap; hard cap writes a
   checkpoint and schedules one continuation; replay grants no second extension.
5. **Compaction**: typed state block preserved; exactly one `started` and one
   terminal `ended|failed` with the authoritative trigger.
6. **Timeout/detach race**: detach wins, timeout does not cancel the job; a
   silent tool escalates the ladder in order; a progressing build is not
   cancelled by the observer.
7. **Deploy fault**: staged failure leaves live files unchanged; health gate
   failure triggers `rolling_back -> rolled_back`; crash between `swapping` and
   `verifying` recovers from `deploy_run` + backup marker.
8. **Replay**: fixture folding through audit produces zero capability-loss
   findings, zero no-op background requests (after dedupe), and confirms
   progressing tools were not observer-cancelled.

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
only the Scheduled/Cancelled job snapshot (`Store::save_job`). P2 rows below
(audit aggregation, deploy) remain design targets; no new perf numbers were
measured in the Wave C implementation handoffs — workspace gate results are
recorded in the Wave C final handoff.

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
this document. Follow-ups for docs 03/08/12/15/29 remain.

| Doc | Update |
|---|---|
| [17 — interfaces](17-interfaces.md) | `## Mission Runtime (P0/P1 shipped; P2 design target)` marks P0+P1 interfaces shipped (ids/types/payloads, `0019`/`0020` tables/repos, runtime mission/capability/verify/continuity APIs, mission routes/SSE, harness rules with reason codes) and P2 design target. |
| [04 — agent runtime](04-agent-runtime.md) | P0+P1 sections marked shipped (Wait Manager/background, verification ledger + async recipes, liveness/repair, capability preservation + P1 broker, mission ledger/checkpoints/recovery, continuity/retry); P2 remains design target. |
| [13 — UI](13-ui.md) | Server wait truth shipped (waits fold, legacy fallback, child/worker button, residual stop note); P2 Session Audit panel and deploy-phase rendering remain design target. |
| [33 — jobs](33-jobs.md) | P0 job wait/notification + verification metadata shipped; P1 shipped covers `JobService::watch`/`set_metadata`/`enqueue_with_metadata`, recipe jobs (`verify:<recipe>`), mission continuation/retry Prompt jobs; P2 `JobKind::Deploy`/SSE/HTTP, lock-wait audit, manifest budgets remain design target. |
| [05 — subagents](05-subagents.md) | Harness orchestration rules shipped (`1a20e88`): organizer Level 4 gate/nesting, foreman singleton, sibling `allow_peers`, foreman direct/topic, key-health selections; cargo lane protocol heading. |
| [14 — config & permissions](14-config-permissions.md) | Complex restriction corrected to side-effect mutation tools only; organizer Level 4 gate; capability profile/PDP precedence, builtin shell-search deny rationale, workspace recipe loader (full manifest P2). |
| [03 — storage](03-storage.md) | Follow-up: migration list `0019_verification_ledger` + `0020_mission_ledger` shipped; `0021_deploy_audit` design target. |
| [08 — goals & observer](08-goals-observer.md) | Non-destructive repair ladder and progress-aware liveness replace elapsed-only expectations; checkpoint-before-destructive. |
| [12 — tools](12-tools.md) | Path-aware secret guard, structured denials, shell background detach through Wait Manager (replaces unsupported note). |
| [15 — performance](15-performance.md) | Ledger/heartbeat/audit resource notes and measured results once implemented. |
| [29 — step budget](29-step-budget.md) | Mission-aware budget extension (`session.execution.mission_step_extended`) and hard-cap checkpoint continuation. |
| [README](README.md) | Row 34 describes P0+P1 shipped / P2 design target. |

Doc rules from `docs/README.md` continue to apply: wire compatibility is
defined by the generated types/openapi, optional fields are omitted, ids are
opaque prefixed strings, and no feature is done without a kill -9 restart test.
