# 04 — Agent runtime

Grounded in upstream v2 (`packages/core/src/session/**`). The Rust runtime keeps
the observable semantics and drops the Effect fiber machinery.

## Session lifecycle

```
prompt → inbox row (durable) → wake actor → execution.started
       → [step] → execution.succeeded → [execution.step_limit when the budget ran out]
                | failed | interrupted
```

- `session_inbox` types: `user`, `synthetic`, `compaction`, `move`, plus our
  additive `peer` (subagent-to-sibling) and `observer` (repair note, or
  host-side compaction advice with `metadata.advice="compact"`). The last two
  are inbox-only kinds: they are reported and promoted as `synthetic` because
  the message union has no `peer`/`observer`, with the sender identity kept in
  the payload (`metadata.source`, `from`, `agent`, `kind`). Delivery is
  `steer` (promote mid-turn) or `queue` (next turn).
- One execution per session at a time. New prompts during an execution are
  admitted, not rejected; `steer` promotes at step boundaries. Only `steer`
  prompts are written to the transcript at admission, in the same transaction
  as the inbox row (`Store::enqueue_steer`); a `queue` row stays inbox-only
  (invisible to the running turn's requests) until the runtime promotes it as
  the next execution.
- `POST /interrupt?resume=` stops the current execution. The `resume` query
  parameter is accepted for wire compatibility and **ignored**: there is no
  paused-execution state in the runtime, so nothing is kept claimed for a
  later continuation. The claim is always released once the turn settles; the
  next execution starts only from a new inbox row (typically the user's next
  prompt).
- `POST /background` detaches every backgroundable foreground wait of the
  session from the request through the shipped Wait Manager
  (`crates/escape-runtime/src/runtime/waits.rs`); the actor and detached job/child
  keep running. Foreground shell jobs and subagent waits register `wait_...`
  entries and `POST /api/session/{sid}/background` keeps its 204/404/503
  idempotent contract. A detached shell wait returns immediately with
  `status:"running"` and durable tool-part metadata `{waitID, background:true,
  notify:true, ...}`; the job continues and completion lands in the durable
  inbox (`msg_job_{job}_{sid}`). A detached foreground subagent wait keeps the
  watcher handoff: the child continues and its final text arrives later as a
  synthetic `<subagent>` message. Explicit background work registers
  `status:"detached"` with `canBackground:false`. `GET /api/session/{sid}/waits`
  and ephemeral SSE `session.wait.updated` expose server wait truth; see
  §Wait Manager below and [34](34-mission-runtime.md) §4.2.

## One turn

1. **Promote inbox** (`Runtime::next_deliverable` / `run_steps`): deliverable
   rows follow strict priority — steered `compaction` (`delivery: "steer"`)
   runs ahead of steered prompts both when idle and at mid-turn step
   boundaries (keeping steered prompt text verbatim after the checkpoint),
   followed by steered prompts (`user`, `synthetic`, `peer`, `observer`),
   followed by `queue` rows (including `compact_context` / observer `queue`
   compactions) in `enqueued_seq` order at turn boundaries. Coalesced `/compact`
   admissions upgrade a pending `queue` compaction to `steer` and wake the
   actor (`admit_compaction`), and any pre-start or external-harness
   (`HarnessTurnHook` / `antigravity-acp`) compaction failure still commits a
   terminal `failed` compaction row + `session.compaction.failed`. Completed
   compactions clear any stale `metadata.acpSessionID` so the next ACP turn
   starts fresh from the new summary boundary. All compaction slash aliases
   (`/compact`, `/compaction`, `/compress`) map to one unified graded
   pipeline (`level` `1..=4`: `light`, `standard`, `deep`, `full`) plus an
   optional focus note, scaling stale-output pruning and preserved
   `keep_tokens` tails (`full` omits `keepID` for a clean-slate summary).
2. **Context**: session, agent, merged permissions, tool snapshot, instruction
   sources. Emit `session.instructions.updated` deltas when sources changed.
3. **Title**: generate if empty (hidden `title` agent, cheap model). A reply that is a provider safety tag (`ds_safety`), a markup or LaTeX wrapper, a question, or a leaked instruction paragraph is discarded. The fallback title is the first eight words of the user prompt.
4. **Estimate prompt**: anchor-based. Find the last assistant message with a
   measured prompt size of `input + cache.read + cache.write` (i.e.
   `Tokens::prompt_tokens()`; the wire `Tokens.input` is NON-cached) for the
   same provider; estimate only messages after it at ~4 chars/token, image
   1500, pdf 2000.
5. **Compaction**: ceiling = `context_window − max(15%, 16k)`; a configured
   `compaction.ceiling_tokens` may only lower it. The trigger is
   `ceiling − buffer`, where `compaction.buffer` (`0`/absent) falls back to
   `max(8_000, context_window / 10)`; the gate is strict `estimate > trigger`,
   evaluated before every request, with at most 3 auto-compactions per turn.
   After a successful automatic or boundary compaction completes, the
   re-trigger anchor `compacted_at_estimate` records the **post-compaction**
   token estimate so subsequent growth past `trigger` can compact again.
   `compaction.auto` defaults to **false**, but an explicit `ceiling_tokens`
   arms the guard even then: an explicit ceiling is a real limit, not just a
   cap on the computed one. `precompute_threshold`/`should_compact` exist in
   `tokens.rs` but are not wired into the turn loop. Summary is itself a
   session request with the fixed 7-section template; native compaction is
   optional.
6. **Request**: build transcript, `session.context` transform hook, deep-copy
   tool defs, apply modality bounds (images: 25 MiB trigger / 15 MiB target,
   oldest demoted to text), inject `expectation` into every tool schema.
7. **Stream**: provider chunks → protocol events. Persist text/reasoning/tool
   input on end-of-fragment, not per delta. Emit deltas on the bus at ~100 ms
   cadence.
8. **Tools**: for each `tool-call`, spawn a task. Ordering is not required for
   execution, but events are monotonic per `tool_call_id`. Results are
   truncated then committed, then `session.tool.success|failed`.
9. **Step end**: usage, cost, snapshot/files diff, finish reason.
10. **Continue** if any non-provider-executed tool ran; otherwise settle.
11. **Idle hook**: last chance to keep the turn alive (goal/observer may inject
    an inbox item). Never runs before durable events are committed.

## Prompt assembly (cache order matters)

System is two parts, exactly:

```
[ agent.system ?? default_system_prompt(tool_names),
  instructions_initial ]
```

`instructions_initial` is a hash-frozen concatenation ordered most-shared →
least-shared:

```
code-mode catalog → MCP catalog → references → skills index →
discovery (AGENTS.md/CLAUDE.md) → builtins (date, <env>) →
project boxes index (root initial epoch only) → tree/session box index →
goal block (ours) → per-session entries
```

- Every source is keyed and hashed. A change emits a delta, never a rewrite of
  history: `session.instructions.updated {delta: {key: hash|"removed"}, text?}`.
  Clearing all boxes or clearing the active goal emits a one-shot empty marker
  (`<boxes status="empty"/>` / `<goal status="cleared"/>`) and unpins deleted
  entries from the epoch snapshot.
- `agent.system` **replaces** the default base prompt, and both `agent.system`
  and `default_system_prompt` append dynamic capability routing (`box_*`,
  `lane`, `code_map`, `compact_context`, `subagent`, `skill_write`)
  filtered strictly to the tools actually present in the turn's `tool_names`.
  Instructions are always appended. A subagent with no system gets the same
  default as its parent.
- When `compact_context` is in `tool_names` and the context pressure estimate
  reaches ≥ 65% of the trigger threshold, the turn loop appends a
  `<system-reminder>` nudging the agent to compact at a natural phase boundary.
  During compaction, if the compaction request overflows the provider context
  window, `shorten_messages_for_compaction_to_limit` caps oversized messages and
  drops middle turns to fit 70% of the window while preserving `keepID`,
  `box_index`, and the caller's `note`/`reason`.
- Skills are advertised as `<available_skills>` filtered by permission,
  `description` present, `autoinvoke !== false`, sorted by id.
- Project box catalog, tree/session box index and goal blocks are instruction
  sources (`oc/project-boxes`, `oc/boxes`, `oc/goal`), so they participate in
  delta updates and prompt caching. `oc/project-boxes` is rendered ONLY at
  initial epoch start for root sessions (`depth == 0`) with key/size/description
  (never content, never auto-injected into subagents, never re-emitted as
  per-step `<system-reminder>` tail spam). `oc/boxes` renders keys/kinds/sizes/
  descriptions for `tree` and `session` boxes; content is loaded explicitly
  through `box_read`/`box_search`. Mid-turn mutations refresh instructions before
  the next step inside the same turn.
- Per-request splices (volatile) go through the `session.context` hook, not the
  prefix; anything that changes per step must not invalidate the cache.

## Tool loop rules

- Tool defs are preserved even when `toolChoice: "none"` (max steps) so the
  prompt cache stays valid.
- Max steps: `agent.steps` (legacy `maxSteps`); the final step runs with
  `MAX_STEPS_PROMPT` and `toolChoice: "none"`. A turn that exhausts the budget
  still settles `succeeded` (it answered), then publishes the durable qualifier
  `session.execution.step_limit {sessionID, steps}` after the terminal and
  records the grammar `step limit reached after N steps` in `idle_reason`. The
  store persists it for `interrupted` outcomes and for step-limit markers,
  whatever outcome records them; every other row keeps it `NULL` (`docs/03`).
  A turn that reaches its step budget is evaluated once against its in-memory
  tool evidence before it is allowed to end ([29](29-step-budget.md)). The
  evaluation is a pure function: no model call, no IO, no clock. A turn showing
  recent progress may receive a bounded extension, published as the durable
  `session.execution.step_extended`; otherwise it ends exactly as before with
  `step limit reached after N steps`.
- Output limit: `finish === "length"` → synthetic `CONTINUE_AFTER_OUTPUT_LIMIT`;
  three consecutive → `output-limit` failure.
- Mid-stream interruption → one `CONTINUE_AFTER_INCOMPLETE_STREAM` retry.
- Overflow before any output → one compaction recovery per step.
- Transport failure with `retry-full` and no output → one fresh-transport retry.
- Provider retries: exponential 2 s → 10 s, 10 attempts, jitter, honor
  `retry-after` as a **floor**, capped at 60 s (`RetryPolicy::max_retry_after`,
  was 15 min; see [17](17-interfaces.md#escape-llm)); transport timeout capped at
  3 retries.
- Timeouts: header 300 s, chunk 900 s (configurable per provider).

## Guards and finalization (Hermes Agent ports)

Three turn-level guards and one shell-level guard were ported from the Hermes
Agent (`verify_on_stop`, `tool_guardrails`, `repetition_guard`,
`terminal_tool_guards`). They are implemented in our crate; the paths below are
ours, not upstream's.

**Verify on stop** — `crates/escape-runtime/src/turn/verify/` (`mod.rs`,
`derive.rs`, `repo.rs`, `shell_parse.rs`, `shell_verify.rs`, `shell_scripts.rs`,
`shell_override.rs`, `nudge.rs`), driven from `turn/mod.rs`
(`verify_on_stop_enabled`, `build_repo_verification_nudge`). P0 shipped: the
decision reads the durable verification ledger (migration
`0019_verification_ledger`: `verification_record`, `verify_nudge`,
`mission_checkpoint`, `mutation_record`) rather than volatile `TurnStats`/
in-memory reliability heuristics. Post-edit mutation groups emit durable
`mutation.recorded` (repo root + snapshot hash); completed shell/job/lane runs
emit `verification.recorded`; nudges emit `verification.nudge` with a durable
cap of **2** per `(session, repo_root, snapshot_hash, blocker_key)`. Wrapped or
scripted verification (`flock`, `timeout`, `env`, `nice`, `bash -lc`/`sh -c`,
`xargs`, known verification scripts, cargo variants, pipelines) is recognized by
the shared classifier, and explicit tool/job metadata `{verification:true|
object, repoRoot?, snapshotHash?, scope?, paths?, recipeID?}` overrides
inference. Evidence is scoped to `(repo_root, snapshot_hash, coverage)`: `root`
covers the repo, `subtree`/`paths` cover prefixes/globs, subtree evidence from
any tree session counts for the root, and unrelated repos or unchanged code
never trigger a nudge. Docs-only edits do not trigger it (`.md`, `.txt`,
`.lock`, `README`, `LICENSE`, … are excluded by `is_code_file`). Before the turn
settles, the runtime appends a user-role system nudge naming changed files (with
repo-scoped radar suggestions) and asking for a real verification command.
Disable: default is **on** (`true`); disable with `verify_on_stop: false` (or
`experimental.verify_on_stop: false`) in config, or `OPENCODE_VERIFY_ON_STOP=0|false|no|off`,
which wins over config. Nothing new is published to the client — the nudge is a
synthetic message in the transcript. Verification matches real test/check
command segments (`echo cargo test` or `grep cargo test` do not count).

**Stall guard** — `crates/escape-runtime/src/turn/stall.rs` (`StallGuard`), recorded
per tool call in `turn/mod.rs`. Trigger: the same tool name with byte-identical
canonical-JSON input **3 times consecutively**, or a cycle of period 2–4
repeated 3 times (A,B,A,B,A,B). History is capped at 32 calls and poller tools
(`process_manage`, `*_poll`) are exempt. Effect: the next request includes a
`[System: Stall Guard Warning: …]` user message telling the model to change
strategy; execution is not blocked and no failure is published. Always on; it
has no config or env switch.

**Repetition guard** — `crates/escape-runtime/src/turn/repetition.rs`
(`is_repetition_dominated`), consulted in `turn/mod.rs` before a
`finish == "length"` continuation. Trigger: ≥ 400 chars and either one ≥ 10-char
line repeated ≥ 4 times covering ≥ 50 % of the text, or a 60-char window
(sampled every 20 chars) seen ≥ 4 times and covering ≥ 50 % of the samples.
Effect: the synthetic `CONTINUE_AFTER_OUTPUT_LIMIT` retry is **suppressed**
(logged as `suppressed length continuation…`) and the turn settles with the
text it already has, instead of spending another step re-requesting a
continuation. Always on; no config.

**Shell hardline + foreground interceptor** —
`crates/escape-tools/src/shell_guard.rs` (`check_shell_command`), called by
`ShellTool::execute` before spawning anything (`crates/escape-tools/src/shell.rs`).
Two layers:

1. *Hardline blocklist* (irreversible): fork bombs; `shutdown -h/-r/now`,
   `reboot`, `poweroff`, `init 0`; redirects/`dd` to raw `/dev/sd*`,
   `/dev/nvme*`, `/dev/hd*`; recursive `rm` targeting `/`, `/*`, `~`, `$HOME`,
   `${HOME}` (note: `-r` alone is enough to block — the force flag is not
   required).
2. *Foreground long-lived interceptor*: a trailing `&` (but not `&&`),
   `nohup`/`disown`/`setsid` prefixes, known servers (`npm run dev`, `pnpm
   [run] dev`, `yarn dev`, `bun dev`, `vite`, `next dev`, `python[3] -m
   http.server`, `cargo watch`) and `docker compose up` without `-d`, because
   they would hold the foreground turn until its 120 s timeout.

`--help`/`--version`/`-h`/`-v` queries are exempt. A block is a normal
`ToolError` — the model sees the reason string, no permission ask is created,
and there is no config override; run bounded commands or the managed shell
instead.

## Cancellation

Cancellation is cooperative but the finalizer is uninterruptible:

1. Set `stopping`, clear the wake doorbell, cancel the stream.
2. Emit `aborted` for running tools, settle the assistant message with
   `STEP_INTERRUPTED`.
3. Publish `session.execution.interrupted{reason: user|shutdown|superseded|inactivity}`.
4. Commit, then release the session claim.

A **user interrupt** (`POST /interrupt` without `resume`, and the UI stop
button that calls it) is broader than one turn:

- It cancels the active execution of the session *and* of every live
  descendant (`Runtime::interrupt` walks the child tree, `interrupt_single` per
  session), so a stopped coordinator does not leave subagents running.
- It withdraws the session's and its descendants' undelivered `session_inbox`
  rows — queued prompts, synthetic/observer rows and queued `compaction` rows —
  before releasing the claim, so no post-stop turn can start from them.
- The settle step persists the reason durably (`session_v2.idle_reason`, see
  `docs/03`), in the same write as `idle_outcome = interrupted`.
- A user stop is **terminal for automation** until the user prompts again:
  goals, observer nudges/repairs and other automation must not restart the
  session on their own (`docs/08`).

A naive `tokio::spawn` that drops the future loses 2–4 events. The Rust actor
owns the step future; cancellation is a token observed at await points, and the
finalizer runs in a separate `spawn` with a hard 5 s budget.

## Crash recovery

On boot, for every session with an execution claim:

- `running` assistant messages with no terminal event → mark
  `STEP_INTERRUPTED`, settle tool calls to `cancelled`.
- `running` compactions → failed, no retry.
- Inbox rows already `delivered` but not promoted → re-promote.
- Background subagent jobs → re-attach if the child still exists, else
  synthesize a failure to the parent.
- Lane tickets → `LaneService::restore` replays queued rows in enqueue order,
  marks `running` rows failed with a restart reason, and resumes the ticket
  counter above every restored id so an id is never reused. Terminal rows are
  only read, never re-published, so a boot cannot wipe their `finished`/
  `output_path`.

All of this is one transaction per session, then one event per change. Shipped
P1 adds mission/checkpoint rehydration, verification reconciliation/watcher
reattach, pending-retry restore and idempotent continuation scheduling
(`escape-runtime/src/recover/**`; see Mission Runtime below).

## Mission Runtime (P0 + P1 + P2 shipped)

P0 behavior is shipped in Wave B (commits `4501e7b`..`fa9d04a`); P1 behavior is
shipped in Wave C (commits `bf21f8a`, `00e41f3`, `423510c`, `0ecaf34`, `f79e716`,
`9970e89`, `4821bab`, plus harness rules `1a20e88`); P2 behavior is shipped in
Wave D (commits `ea74265`, `d81fa37`, `99d5257`, `94a1b95`, `5f7360a`,
`2a36eec`). Design details live in [34](34-mission-runtime.md) §4–§6, and
shipped API names in
[17](17-interfaces.md#mission-runtime-p0p1p2-shipped).

### Wait Manager and real background (P0 — shipped)

- Per-session `WaitManager` (`crates/escape-runtime/src/runtime/waits.rs`;
  `wait_` ids, `WaitHandle`, `Runtime::waits_snapshot`, `request_background`
  shim) replaces `ActorHandle.background: AtomicBool` (removed); a wait is
  `foreground`, `detached` or terminal (`completed|failed|cancelled|timeout`),
  transitions atomic first-wins, and `request_background` detaches all
  backgroundable foreground waits idempotently. The registry is in-memory
  (restart clears it); P1 mirrors transitions + `wait.background_requested`
  into `mission_event` (`mission/waits.rs`) and checkpoints include `activeWaits`.
- Foreground conveyor shell jobs register `{kind:"shell", targetID:job_id,
  canBackground:true}`; on detach they do not suppress notification or
  unsubscribe, return `{status:"running", background:true, notify:true,
  waitID}` immediately, persist durable tool-part metadata, and deliver
  completion via the durable inbox (`msg_job_{job}_{sid}`).
- Foreground subagent waits keep the watcher handoff; explicit background
  spawn/continue/partition registers `detached` with `canBackground:false`.
- Register/detach/settle publish ephemeral `session.wait.updated`
  `{sessionID, wait: WaitInfo}`; `GET /api/session/{sid}/waits`
  (`crates/escape-server/src/data/session/waits.rs`) returns active waits and
  `POST /background` stays 204/404/503 idempotent. UI and the waits route read
  server wait truth; blocking is derived from `foreground` waits, not
  transcript scanning. See [13](13-ui.md) and [34](34-mission-runtime.md) §4.2.

### Verification ledger and classification (P0 — shipped)

- `verify_on_stop` reads a durable event-sourced ledger (migration `0019`:
  `verification_record`, `verify_nudge`, plus P0 `mission_checkpoint` and
  `mutation_record`) emitted as `verification.recorded`, `verification.nudge`,
  `mutation.recorded`, `checkpoint.created` and projected in the same SQLite
  transaction; `TurnStats` is reduced to `tool_calls`/`tool_text`.
- Shared shell classification (`turn/verify/{shell_parse,shell_verify,shell_scripts,shell_override}.rs`)
  recognizes `flock`, `timeout`, `env`, `nice`, `bash -lc`/`sh -c` clusters,
  `xargs`, scripts and pipelines; job/tool metadata `{verification:true,
  repoRoot?, snapshotHash?, scope?, paths?, recipeID?}` overrides inference.
- Evidence is scoped to `(repo_root, snapshot_hash, coverage)` (`repo.rs` never
  falls back to bare `/root`; snapshot SHA-256 over sorted
  `(repo-relative path, content digest)`): root scope covers the repo;
  subtree/paths cover listed prefixes/globs; valid subtree evidence counts for
  the root without root shell; unchanged code and unrelated repos never nudge;
  a blocker signature is capped at 2 nudges per
  `(session, repo_root, snapshot_hash, blocker_key)` (`verify_nudge`).
- Shipped P1 async verification (`turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`,
  `oc_config::load_workspace_recipes`): `enqueue_verification_recipe` claims
  `verify:{missionID}:{repoRoot}:{snapshotHash}:{recipeID}`, enqueues/coalesces
  a `JobKind::Command` labelled `verify:<recipe>` with
  `{verification:{..., managed:true}}` metadata, and the watcher emits durable
  `verification.queued`/`started`/`recorded` (same `ver_` id; timeout/cancel/
  restart mapped; stale snapshot keeps newer edits); `auto_enqueue_verification`
  queues configured `async:true` recipes and `verify_on_stop` suppresses the
  nudge while pending/newly queued; boot reattaches watchers via
  `reattach_verification_watchers`.

### Progress-aware liveness and non-destructive repair (P0 — shipped)

- Throttled progress heartbeats (≤ 1/s, no DB writes; `Runtime::note_progress`
  in `runtime/liveness.rs` → `ObserverEngine::note_progress`) from stream
  deltas, tool output/job log writes, `report_tool_progress`/`apply_tool_progress`,
  child activity and step boundaries update `FlightStrip.last_progress_ms`;
  overdue uses `max(started, last_progress_ms)` and the global stall check uses
  last activity including job progress. `ObserverConfig` adds
  `hard_no_progress_s`/`hard_deadline_s`.
- Repair escalates `Notify → Steer → Requeue (wired retry_tool) → Checkpoint →
  destructive (CancelTool|RestartSubagent|Interrupt|CompactContext)`, with
  destructive actions only after a hard no-progress window and a prior
  non-destructive attempt (or deadline), never on a parent/coordinator with
  active children. Runtime `destructive_guard` enforces duplicate suppression,
  active-descendant refusal and the prior-attempt rule, then commits durable
  `Runtime::write_checkpoint` (`checkpoint.created` → `mission_checkpoint`,
  trigger `observer.repair`) before acting; checkpoint failure aborts and falls
  back to durable `Notify`. `RepairCommand` adds `Notify`/`Steer`/`Requeue`/
  `Checkpoint`; legacy `RetryTool` maps to idempotent requeue. Checkpoint
  `state` now carries the full typed mission state including `activeWaits` and
  resolved `missionID` when an active mission exists (see the P1 section below).

### Capability preservation and structured denials (P0 — shipped)

- Complex Level ≥ 2 strips only side-effect mutation tools (`write`, `edit`,
  `patch`, `symbol_edit`) at the primary root
  (`turn/session/instructions.rs::is_complex_root_restricted_tool`); `read`,
  `glob`, `grep`, `code_intel`, `code_map`, `shell`, `job`, `lane` and
  orchestration/plan/verify/coordinate tools remain at every depth/role/flag.
  `organizer` keeps `job`/`lane` visible via resource-scoped allow filtering.
- Denials become `PolicyDenial {reasonCode, action, resource, alternative,
  message, source}` attached as `ToolState::Error.metadata.policy`, suffixed in
  error text (`[reason_code=<code>; <alternative.description>]`) and emitted
  durably once as `policy.denied`; implemented codes are `protected_artifact`,
  `permission_rule_denied`, `user_denied`, `shell_search_builtin_deny`,
  `external_directory_denied`, `shell_guard_denied`,
  `complex_side_effect_denied` (the P1 broker ships `capability_not_in_profile`
  and P2 ships `live_path_protected` below). Builtin shell-search denies stay for `explore` and `heavy`
  (rationale in doc 34 §4.5.2), piped stream shapers stay allowed, and a
  session override can allow. MCP and ACP hooks have structured parity;
  `AcpSessionPolicy.restrict_direct_tools` is now `false` (blanket block removed;
  local CLI MCP mutation tools rely on the ACP permission hook — residual risk).
- P1 broker/PDP shipped (`crates/escape-runtime/src/capability/**`,
  `escape-tools/src/capability*`): `Runtime::effective_capability_profile` computes
  base mission profile ∩ ancestor `mission.capability.delegated` layers
  (primary core actions `fs.read`/`fs.search`/`git.read`/`verify`/`delegate`
  exempt); one PDP (`PolicyContext`, `PdpDecision`, `evaluate_pdp`) authorizes
  tool execution + MCP bridge with structured `capability_not_in_profile`
  denials (`deploy` missing grant/service and mission `protectedPaths`
  included), `subagent` `capabilities` delegation, computed tool lists, and ACP
  hook parity (native ACP hook remains tracing-only). P2 adds
  `WorkspaceManifestPolicy` from the session workspace manifest containing
  manifest `livePaths`, top-level/repo `protectedPaths`, service `livePath`/
  `livePath/**` and default `*.db`/`*.db-wal`/`*.db-shm` patterns; side-effect
  intents touching them deny `live_path_protected` (source
  `manifest_live_path`, job-deploy alternative, durable `policy.denied` +
  audit row) while read-only core stays allowed. Deploy (`job` action `deploy`)
  is allowed iff the profile grants `deploy` and the manifest configures a
  service; invalid manifests fail open for runtime tool auth (warning logged).

### Mission ledger, checkpoints and recovery (P1 — shipped)

- Migration `0020_mission_ledger` (`crates/escape-store/src/schema/extensions.rs`)
  creates `mission`, `mission_event` (dense per-mission `seq`),
  `mission_plan_node`, `policy_denied`, `mission_delivery` and reuses the P0
  `0019` checkpoint/mutation/verification tables. Store service
  `crates/escape-store/src/mission/**` (`MissionRow`/`NewMission`/`MissionUpdate`,
  `MissionEventRow`, `PlanNodeRow`, `PolicyDeniedRow`, `MissionDeliveryRow`;
  `create_mission`, `get_mission`, `active_mission`, `latest_mission`,
  `update_mission`, `append_mission_event`, `mission_events`, `upsert_plan_node`,
  `set_plan_node_status`, `list_plan_nodes`, `insert_policy_denied`,
  `list_policy_denied`, `claim_delivery`, `list_deliveries`,
  `count_delivery_prefix`) and projections `event/project_mission.rs` (mission
  resolution from payload `missionID` else active mission for the session root;
  mirroring into `mission_event`; `verification.queued`/`.started` row upserts;
  `policy.denied` audit row; mission id mirroring for
  `verification.*`/`mutation.recorded`/`checkpoint.created`).
- Runtime service
  `crates/escape-runtime/src/mission/{mod,lifecycle,events,plan,waits,checkpoint_state,mutation}.rs`
  exports `default_capability_profile`, `default_budget`, `MissionRepoState`
  and `Runtime` lifecycle/plan/update helpers (`active_mission`,
  `mission_for_session`, `ensure_active_mission`, `set_mission_status`,
  `sync_mission_from_goal`, `mission_checkpoint`, `append_mission_event`,
  `mission_events`, `update_mission_*`, `delegate_capabilities`,
  `upsert_plan_node`/`set_plan_node_status`/`list_plan_nodes`,
  `mission_unverified_states`). Root turns/tool paths auto-create or reuse one
  active mission per root; paused latest resumes; terminal/blocked latest opens
  a new epoch with `parent_mission_id`; transitions enforce
  `MissionStatus::can_transition_to`; objective comes from prompt/title.
  Mutations record the real `toolCallID` (`turn/tools/run/{post_edit,execution}.rs`);
  wait transitions and `wait.background_requested` mirror into `mission_event`.
- Checkpoints are written on `turn.settle`, `step_limit`, before observer
  destructive repair (`observer.repair`), pre/post compaction (`compaction`),
  boot recovery (`recovery`), mission status transitions (`status`) and manual
  `POST /api/session/{sid}/mission/checkpoint` (`manual`), and carry the typed
  state (goal, constraints, plan/current node, capability profile, budget,
  repos/unverified, activeWaits, children/jobs/watermarks, step). Routes
  `GET /api/session/{sid}/mission` and `POST .../mission/checkpoint` live in
  `escape-server/src/data/session/mission.rs` (`404 SessionNotFoundError` /
  `404 MissionNotFoundError`, `503 ServiceUnavailableError`; optional fields
  omitted).
- Boot recovery (`recover/boot.rs`, `recover/mission.rs`, `recover/verify.rs`):
  `Runtime::recover()` returns `RecoveryOutcome {interrupted, missions,
  inbox_woken}`; interrupted `running` verification rows terminalize with the
  same `ver_` id (`restart:verification_interrupted`), queued rows reattach via
  C3 `reattach_verification_watchers`; active missions rehydrate root + plan +
  latest non-`recovery` checkpoint; recovery skips user-stopped/archived/woken/
  live-wakeup/actor-running roots without consuming keys, caps `resume:` claims
  at 3 (status `Blocked`), claims `resume:{mission_id}:{anchor}` before
  enqueuing a `JobKind::Prompt` label `runtime:mission_resume` (priority 100,
  delay 1500 ms, root owner/notify), then writes checkpoint trigger `recovery`
  (excluded from anchor selection). Durable inbox rows deliver once and suppress
  duplicate continuation. The host detached-shell `<job-completed>` bridge
  race is fixed in `oc-cli/src/job/delivery.rs` and covered by
  `oc-cli/tests/detached_shell_notification.rs`.

### Context, step and provider continuity (P1 — shipped)

- Step budget: existing `step_budget.*` and `session.execution.step_extended`
  stay; `session.execution.mission_step_extended {sessionID, missionID, steps,
  totalSteps, grantIndex, reason}` (`turn/budget/mission.rs`) is emitted when
  base policy denies, cap ≥ `min_cap` and an active mission has a non-terminal
  plan node; `maxAutoExtensions` (default 2, 0 disables), optional `maxSteps`,
  no thrash/recent success; replay in `turn/step_grants.rs` accepts only active
  mission grants up to caps fail-closed. Hard cap (`turn/settle.rs`) writes
  checkpoint trigger `step_limit` (step = cap), skips the `turn.settle`
  checkpoint, claims `continue:{mission_id}:{checkpoint_id}` (prefix cap 3) and
  enqueues a `JobKind::Prompt` label `runtime:mission_resume` (delay 1500 ms)
  or yields visibly.
- Compaction: `turn/compaction/mission_state.rs` builds a bounded `missionState`
  from the ledger; `execute.rs` writes pre/post checkpoints trigger `compaction`,
  stores `missionState` on running/completed rows and sends a
  `<mission-state>{json}</mission-state>` block via
  `compaction_summary_instruction_with_mission_state`; the failure path keeps
  only the pre checkpoint and preserves exactly one
  `session.compaction.started → ended|failed` pair with the authoritative
  `trigger`; completed-row instructions are invalidated and
  `refresh_turn_instructions` rehydrates profile/tools/system from the ledger;
  `stable` boxes survive and `temporary` boxes expire.
- Provider 429/503 keeps no model fallback: same-model `KeyPool` rotation plus
  `runtime:auto_retry` `JobKind::Prompt` enqueued with `enqueue_with_metadata`
  `{"retry":{attempt,maxAttempts,scheduledAt,atMs,delayMs,sessionID,
  assistantMessageID,message,error,idempotencyKey,model?,missionID?}}`; claim
  key `retry:{session_id}:{attempt}:{assistant_message_id}` before enqueue,
  backoff `[10s,25s,60s,120s]` max 4 attempts, explicit `Retry-After` honored
  (clamp 2s..180s via `restore_retry_after_hint`), runtime sync-persists
  Scheduled/Cancelled job snapshots (`Store::save_job`), and boot
  `restore_pending_retries` rehydrates/cleans consumed/duplicate jobs. Residual:
  at-least-once prompt wakeup in the tiny window before the synthetic inbox row
  commits (deterministic `msg_{job}_{run}` prevents duplicate transcript rows).

### Workspace manifest, Safe deploy and Session Audit (P2 — shipped)

- **Workspace manifest** (`docs/34` §6.1, `docs/14`): strict
  `oc_config::load_workspace_manifest` parses `.escape-agent/workspace.json`
  JSONC (repos, recipes, protected/live paths, services with health/hooks,
  budgets); absent -> safe empty default; invalid -> `WorkspaceError` (HTTP
  `GET /api/workspace` returns `500 WorkspaceManifestError`, runtime PDP/audit
  log warn and fall back to empty/default budgets). Manifest live/protected/DB
  sidecar paths feed the single PDP (`live_path_protected`, alternative job
  deploy); deploy gate requires `deploy` grant + configured service; budgets
  drive `escape-jobs` preflight (`ResourceProbe`, `JobError::BudgetExceeded`,
  disk/RAM floors + heavy/cargo caps, `targetDir`).
- **Safe deploy lifecycle** (`docs/34` §6.2, `docs/33` §5.1):
  `JobKind::Deploy` (`"deploy"`) + `DeployRunner` seam executes
  `pending -> staging -> staged -> swapping -> restarting? -> verifying ->
  succeeded` (or `dryRun`: `pending -> staging -> staged -> verifying ->
  succeeded`). Staging isolates copy/build under
  `.escape-agent/deploy-staging/<job_id>` excluding `.git`/`target`/live+
  protected paths/DB sidecars; staged validates version/artifact and records a
  raw sha256 digest; swap backs up an existing target to
  `.<name>.deploy-rollback-<job_id>` (retained on success), fsyncs and renames
  atomically on the same filesystem; hooks run stop/start (60 s); verifying
  runs health command/URL (defaults 5000 ms, 5 retries) + post-deploy recipes.
  Pre-swap failure -> `failed` with live untouched; later failure ->
  `rolling_back -> rolled_back` (or `rollback_failed` critical error). Every
  transition persists `deploy_run` synchronously then appends ledger-only
  `deploy.phase` `mission_event` (when session/active mission resolves) and
  publishes ephemeral `job.deploy.phase`; live DB/WAL/SHM are never staged,
  swapped or rewritten. Kill -9 recovery at boot (`recover_deploy_runs`) fails
  pre-swap open phases (cleanup staging) and restores backup for post-swap
  open phases (`rolling_back -> rolled_back|rollback_failed`), idempotently,
  syncing job message via `JobService::fail_job`.
- **Session Audit self-diagnostics** (`docs/34` §6.3, `api/session/{sid}/audit`):
  `Runtime::session_audit_report` / `session_audit_report_with` builds the on-
  demand `SessionAuditReport` from bounded indexed store queries (`audit_*`),
  manifest budgets and an injectable `ResourceProbe`: policy denials/patterns/
  recent, verification nudges/loops/derived unverified/recent, background wait
  counters, observer repairs/cancellations/checkpoints, retained job counts and
  lock-wait total/max/p95, durable step/token/extension/limit/compaction usage,
  live resources + target dirs, and 8 deterministic warnings
  (`verify_nudge_loop`, `background_noop`, `observer_cancellations`,
  `policy_denial_pattern`, `job_lock_wait`, `resources_low` critical,
  `unverified_changes`, `step_limit_hits`) controlled by `AuditThresholds`.
  `GET` defaults `scope=tree` (bounded 200 sessions), optional `since` epoch
  ms; `400 SchemaError`/`404 SessionNotFoundError`/`503 ServiceUnavailableError`;
  bare report JSON (camelCase, optional fields omitted). UI dialog is shipped
  (`docs/13`); this is diagnostic/read-only and never a gate.
- **Fault-injection and replay** (`docs/34` §6.4): offline
  `escape-server/tests/fault_injection` suite (17 tests covering scenarios 1–8)
  and constructed/anonymized `escape-testkit/fixtures/mission-runtime/incident.jsonl`
  replay asserting 0 capability loss, 0 effective no-op detach after dedupe,
  and progressing tools not observer-cancelled.

## Extension seams (ours)

| Seam | Purpose |
|---|---|
| `session.context` transform | volatile splices (observer nudge, goal reminder) |
| pre-step gate | observer may veto/repair before a provider call |
| post-step | observer gets the terse step record (no text) |
| `session.idle` | goal/observer continuation decision |
| host compaction adviser | deterministic per-tick token-pressure check; publishes `observer.advised`, never a hook and never the LLM observer |
| `tool.execute.before/after` | permission, lanes, expectation settlement |
| `instructions` source | project boxes index, tree/session box index, goal, skill index, discovery |

## Transport resilience and credential preference

- **`ModelRef.credentialID`**: optional explicit key selection carried from the main agent's composer / session model or passed into a subagent via `subagent(key=...)`. `Runtime::credential_pool_for` places that preferred credential (or `"env"` when `"env"` is requested) first in the attempt order while keeping healthy backup keys on the same provider+model available for same-model rotation on quota, rate-limit, or transport failure (`Auth` / `Quota` update the durable `credential.active` pointer; `RateLimit` / `Transport` / `EmptyResponse` only enter in-memory cooldown).
- **Stream close / transport retries**: premature EOF (`provider failure (transport): provider stream closed before completion`) and `EmptyResponse` retry across healthy keys and up to `TRANSPORT_MAX_ATTEMPTS = 3` bounded jittered backoff attempts before settling as a turn error. When a partial draft assistant message had streamed text before closing with zero executed tool calls, that partial failure draft is marked superseded/dropped from the clean retry transcript so the retry attempt resumes cleanly.

## Harness Mechanics & Consequences (system prompt guidance)

`append_capability_routing` in `crates/escape-runtime/src/prompt/mod.rs` injects a tool-filtered concise guide inside `system_prefix` so built-in agents (including `engineer`, `architect`, `general`, `ui`, which override `default_system_prompt` via `system`) accurately know harness mechanics and side effects:
- `shell`: commands inherit the server cgroup unless detached; never run `systemctl stop/restart/reload` on the host service directly in `shell` (use `systemd-run --on-active=1 ...` or external handoff).
- `subagent`: spawns execute in the background by default; main agents can supply `key` (`credentialID` or `"env"`) to pin a specific provider credential (subagents inherit parent `credentialID` when `ModelSource::Parent` applies); avoid passing unconfigured model names.
- `roster`: waits for *active* children (`status == "busy"`) and wakes on transition to any terminal status (`completed`, `failed`, `interrupted`, `archived`, `suspended`, `idle`) or *newly arrived* unread inbox messages, without polling every 200ms in a tight loop on stale queued items.
- `talk` / `session_write`: `talk` enqueues a waking peer message; `session_write` injects a peer/instruction turn into a child/sibling and immediately wakes an idle target (`subagents.siblings.wake`). Both materialize on the target's main timeline.
- `box_*` / `compact_context` / `verify_on_stop` / `key_health`: summarized concisely filtered by the caller's enabled tool set.
