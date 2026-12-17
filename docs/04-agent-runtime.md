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
  (`crates/oc-runtime/src/runtime/waits.rs`); the actor and detached job/child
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
3. **Title**: generate if empty (hidden `title` agent, cheap model).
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
  was 15 min; see [17](17-interfaces.md#oc-llm)); transport timeout capped at
  3 retries.
- Timeouts: header 300 s, chunk 900 s (configurable per provider).

## Guards and finalization (Hermes Agent ports)

Three turn-level guards and one shell-level guard were ported from the Hermes
Agent (`verify_on_stop`, `tool_guardrails`, `repetition_guard`,
`terminal_tool_guards`). They are implemented in our crate; the paths below are
ours, not upstream's.

**Verify on stop** — `crates/oc-runtime/src/turn/verify/` (`mod.rs`,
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

**Stall guard** — `crates/oc-runtime/src/turn/stall.rs` (`StallGuard`), recorded
per tool call in `turn/mod.rs`. Trigger: the same tool name with byte-identical
canonical-JSON input **3 times consecutively**, or a cycle of period 2–4
repeated 3 times (A,B,A,B,A,B). History is capped at 32 calls and poller tools
(`process_manage`, `*_poll`) are exempt. Effect: the next request includes a
`[System: Stall Guard Warning: …]` user message telling the model to change
strategy; execution is not blocked and no failure is published. Always on; it
has no config or env switch.

**Repetition guard** — `crates/oc-runtime/src/turn/repetition.rs`
(`is_repetition_dominated`), consulted in `turn/mod.rs` before a
`finish == "length"` continuation. Trigger: ≥ 400 chars and either one ≥ 10-char
line repeated ≥ 4 times covering ≥ 50 % of the text, or a 60-char window
(sampled every 20 chars) seen ≥ 4 times and covering ≥ 50 % of the samples.
Effect: the synthetic `CONTINUE_AFTER_OUTPUT_LIMIT` retry is **suppressed**
(logged as `suppressed length continuation…`) and the turn settles with the
text it already has, instead of spending another step re-requesting a
continuation. Always on; no config.

**Shell hardline + foreground interceptor** —
`crates/oc-tools/src/shell_guard.rs` (`check_shell_command`), called by
`ShellTool::execute` before spawning anything (`crates/oc-tools/src/shell.rs`).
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

All of this is one transaction per session, then one event per change.

## Mission Runtime (P0 shipped; P1/P2 design target)

P0 interfaces and behavior below are shipped in Wave B (commits
`4501e7b`..`fa9d04a`); P1/P2 entries remain design target — not yet implemented.
Design details live in [34](34-mission-runtime.md) §4 (P0) and §5–§6 (target),
and shipped API names in [17](17-interfaces.md#mission-runtime-p0p1p2).

### Wait Manager and real background (P0 — shipped)

- Per-session `WaitManager` (`crates/oc-runtime/src/runtime/waits.rs`;
  `wait_` ids, `WaitHandle`, `Runtime::waits_snapshot`, `request_background`
  shim) replaces `ActorHandle.background: AtomicBool` (removed); a wait is
  `foreground`, `detached` or terminal (`completed|failed|cancelled|timeout`),
  transitions atomic first-wins, and `request_background` detaches all
  backgroundable foreground waits idempotently. The registry is in-memory only
  (restart clears it; P1 `wait.*` ledger mirror is target).
- Foreground conveyor shell jobs register `{kind:"shell", targetID:job_id,
  canBackground:true}`; on detach they do not suppress notification or
  unsubscribe, return `{status:"running", background:true, notify:true,
  waitID}` immediately, persist durable tool-part metadata, and deliver
  completion via the durable inbox (`msg_job_{job}_{sid}`).
- Foreground subagent waits keep the watcher handoff; explicit background
  spawn/continue/partition registers `detached` with `canBackground:false`.
- Register/detach/settle publish ephemeral `session.wait.updated`
  `{sessionID, wait: WaitInfo}`; `GET /api/session/{sid}/waits`
  (`crates/oc-server/src/data/session/waits.rs`) returns active waits and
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
  `state` currently carries `schemaVersion`, `trigger`, optional
  `step`/`activeChildren`/`openJobs` (`activeWaits` not yet wired).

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
  `complex_side_effect_denied` (`capability_not_in_profile`/`live_path_protected`
  remain P1/P2). Builtin shell-search denies stay for `explore` and `heavy`
  (rationale in doc 34 §4.5.2), piped stream shapers stay allowed, and a
  session override can allow. MCP and ACP hooks have structured parity;
  `AcpSessionPolicy.restrict_direct_tools` is now `false` (blanket block removed;
  local CLI MCP mutation tools rely on the ACP permission hook — residual risk).

### Mission ledger, checkpoints and recovery (P1 — design target; P0 checkpoint writer shipped)

- **P0 shipped subset:** `Runtime::write_checkpoint` (`runtime/checkpoint.rs`,
  `CheckpointInfo`) emits durable `checkpoint.created` and projects a
  `mission_checkpoint` row; `mutation.recorded` projects `mutation_record`.
- **P1 target (not yet implemented):** migration `0020` adds `mission`,
  `mission_event` (dense per-mission `seq`), `mission_plan_node`,
  `policy_denied` and `mission_delivery` (and promotes the P0
  `mission_checkpoint`/`mutation_record` `mission_id` columns); mutations are
  recorded at the tool execution choke points; derived unverified state is
  computed from the ledger.
- Checkpoints are written on turn settle, step-limit exhaustion, before
  observer destructive repair, pre/post compaction, boot recovery, mission
  status transitions, deploy phases and manual `POST /mission/checkpoint`.
- Boot recovery rehydrates mission + checkpoints, reattaches or terminalizes
  open jobs/children, resumes from the last committed step without re-running
  committed tool calls, and enqueues at most one recovery continuation keyed
  `resume:{mission_id}:{checkpoint_id}`; durable inbox rows deliver without
  loss and side effects are idempotent via `mission_delivery`.

### Context, step and provider continuity (P1 — design target)

- Step budget: existing `step_budget.*` and `session.execution.step_extended`
  stay; mission-aware extension on progress up to the mission cap; hard cap
  writes a checkpoint and schedules an idempotent continuation.
- Compaction includes a typed mission state block (goal, constraints, plan,
  capability profile, budget, repo snapshots/unverified, checkpoints, open
  waits/jobs/children, watermarks), preserves exactly one
  `session.compaction.started → ended|failed` pair, and rehydrates
  instructions/tool list/profile from the ledger; `stable` boxes survive.
- Provider 429/503 keeps no model fallback: same-model key rotation plus
  durable `runtime:auto_retry` with persisted attempts and idempotency keys so a
  restart during backoff resumes the same model without duplicate schedules.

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

`append_capability_routing` in `crates/oc-runtime/src/prompt/mod.rs` injects a tool-filtered concise guide inside `system_prefix` so built-in agents (including `engineer`, `architect`, `general`, `ui`, which override `default_system_prompt` via `system`) accurately know harness mechanics and side effects:
- `shell`: commands inherit the server cgroup unless detached; never run `systemctl stop/restart/reload` on the host service directly in `shell` (use `systemd-run --on-active=1 ...` or external handoff).
- `subagent`: spawns execute in the background by default; main agents can supply `key` (`credentialID` or `"env"`) to pin a specific provider credential (subagents inherit parent `credentialID` when `ModelSource::Parent` applies); avoid passing unconfigured model names.
- `roster`: waits for *active* children (`status == "busy"`) and wakes on transition to any terminal status (`completed`, `failed`, `interrupted`, `archived`, `suspended`, `idle`) or *newly arrived* unread inbox messages, without polling every 200ms in a tight loop on stale queued items.
- `talk` / `session_write`: `talk` enqueues a waking peer message; `session_write` injects a peer/instruction turn into a child/sibling and immediately wakes an idle target (`subagents.siblings.wake`). Both materialize on the target's main timeline.
- `box_*` / `compact_context` / `verify_on_stop` / `key_health`: summarized concisely filtered by the caller's enabled tool set.
