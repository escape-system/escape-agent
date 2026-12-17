# 33 — Job Conveyor, Scheduler, Foreman Coordinator & Self-Restart (`oc-jobs`)

Status: Active spec (replaces legacy `oc-lanes`; legacy `builder` id normalizes to built-in `foreman`). P0 and P1 Mission Runtime extensions are shipped; P2 targets are marked below.

## 1. Goals

Replace the legacy single-purpose `oc-lanes` ticket queue with a unified, durable **job conveyor belt** (`oc-jobs`):

1. **Conveyor & Timer Scheduler**:
   - Unified SQLite persistence (`job` table, `job_<n>` IDs) combining resource-serialized shell commands (`cargo:*`, `node:*`, `gpu`, `network`, `restart`, `default`), delayed/interval/cron timers, dependency chains (`depends_on`), and self-restart checkpoints.
   - Automatic `tree_rev` coalescing for active build/test runs so identical `(lane, command, cwd, tree_rev)` submissions reuse one live job without cancelling shared work on subscriber timeout.
2. **Conveyor Supervisor Operations (`merge`, `split`, `hold`, `release`, `order`)**:
   - Queued or `held` jobs can be inspected, held, reprioritized, merged into a single consolidated compound command (forwarding all subscribers and completion waiters), or split into parallel or sequential `depends_on` jobs.
3. **LLM Notifications**:
   - Async jobs (`notify: true` default on queued/scheduled/released jobs, timed-out waits, and background shell jobs) automatically notify every subscribed/waiting `notify_session_id` upon reaching terminal status (`succeeded`, `failed`, `cancelled`, or compound completion via `merged -> target_id`) by enqueuing a durable inbox message and waking `Runtime::notify`.
   - Foreground callers that await completion inline suppress duplicate wakeup spam.
4. **LLM Conveyor Manager (`foreman`; built-in coordinator, legacy `builder` id alias)**:
   - Built-in subagent `foreman` (`mode: "subagent"`, default `role: "coordinator"`, `steps: 120`).
   - Like `organizer` (which manages worker subagents and keys), `foreman` manages the `job` conveyor belt: inspects queue depth, holds, merges duplicate/batchable verification jobs, splits monolithic or failing pipelines, schedules follow-up timers/crons, runs CI gates cleanly, and coordinates safe bot self-restarts.
   - Read-only on source files (`edit`/`write`/`patch` denied); allowed `job`, `shell`, `read`, `glob`, `grep`, `code_intel`, `subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `box:read`, `box:write`, `external_directory`.
   - Legacy `builder` id normalizes to `foreman` via `oc_config::normalize_agent_id`.
5. **Bot Self-Restart**:
   - `job(action="restart", reason?, resume_prompt?, delay_ms?, depends_on?)` and `POST /api/job/restart` persist a durable `restart` job (`pending_restart` once triggered) to SQLite synchronously BEFORE returning the ack and cancelling server shutdown.
   - Graceful shutdown drains in-flight actors/LSP/ACP/PTY and drops SQLite locks cleanly.
   - Under process supervisors (`INVOCATION_ID` / `NOTIFY_SOCKET` present, e.g. `systemd` `Restart=always`), exiting `0` restarts cleanly; standalone Unix `opencode serve` re-execs itself via safe `CommandExt::exec` after dropping sockets and locks.
   - On next boot, `JobService::restore` promotes `pending_restart` rows to `succeeded`, computes downtime, emits `job.restart_resumed`, and delivers `<job-restart-complete>` + `resume_prompt` into `notify_session_id` via `Delivery::Queue` + `Runtime::notify`.

## 2. State Machine & Types (`oc-jobs`)

### `JobKind`

- `command`: runs a shell script in `cwd` via `JobRunner` under lane semaphore concurrency (`cargo:*`=1, `node:*`=1, `gpu`=1, `network`=4, `restart`=1, `default`=8).
- `prompt`: timed/cron/dependency wakeup delivering `prompt` to `notify_session_id`.
- `restart`: triggers controlled server restart and resumes `notify_session_id` after boot with `resume_prompt`.

### `JobState`

| State | Meaning | Terminal? |
|---|---|---|
| `scheduled { run_at }` | Waiting until `now >= run_at` (one-shot delay, timestamp, interval, or cron next tick). | No |
| `waiting_dep { depends_on }` | Waiting until all parent job IDs succeed (fails if any dependency fails/cancels). | No |
| `held` | Paused on the conveyor belt by `foreman`/operator until `release`, `merge`, `split`, or `cancel`. | No |
| `queued` | Eligible in lane priority queue (`priority DESC, seq ASC`). | No |
| `running` | Actively executing under lane semaphore or firing wakeup. | No |
| `pending_restart` | Checkpointed synchronously to SQLite immediately prior to shutdown/respawn. | No |
| `succeeded { exit }` | Completed (`exit == 0` for commands/prompts/restarts). | Yes |
| `failed { exit }` | Command exited non-zero, dependency failed, or runner interrupted by crash/restart. | Yes |
| `cancelled` | Explicitly cancelled by user/agent/`shutdown()`. | Yes |
| `merged { target_id }` | Folded into compound job `target_id`; original requester notifications transfer to `target_id`. | Yes |

### SQLite Persistence (`job` table)

- Table `job` stores durable snapshots (`id`, `kind`, `lane`, `command`, `cwd`, `prompt`, `reason`, `priority`, `owner_session`, `notify_session_id`, `notify_on_finish`, `state`, `depends_on_json`, `parent_job_id`, `merged_into`, `when_json`, `tz`, `run_at`, `next_due_at`, `run_count`, `queued_ms`, `started_ms`, `finished_ms`, `exit_code`, `message`, `output_path`, `metadata_json`).
- Schema migration imports existing historical `lane_ticket` rows (with `tkt_` IDs mapped cleanly and numeric counter initialized above both `job_` and `tkt_` suffixes) without altering/dropping legacy `lane_ticket` data.

## 3. Coordinator Merge & Split Semantics

- **`merge_jobs(job_ids, command?, separator?, priority?, owner_session?, label?)`**:
  - Validates `job_ids.len() >= 2`; every source job must exist, hold `JobKind::Command`, and be in `Queued`, `Held`, `Scheduled`, or `WaitingDep` state (never `Running` or terminal).
  - If `command` is omitted, validates matching `(lane, cwd)` across sources and joins source commands using `separator` (default `" && "`).
  - Atomically inserts one new `Job` on the conveyor (inheriting union of `notify_session_id` / subscribers, `priority.unwrap_or(max source priority)`, union of external `depends_on`, earliest `run_at` if all scheduled), and transitions every source job to `JobState::Merged { target_id }`.
  - When `target_id` later completes/fails/cancels, ALL transferred subscribers and `notify_session_id` targets are notified.
- **`split_job(job_id, commands, sequential?, priority?, reason?)`**:
  - Validates `commands.len() >= 2` and target job is `JobKind::Command` in `Queued`, `Held`, `Scheduled`, or `WaitingDep`.
  - Spawns one child `Job` per command (`parent_job_id = Some(job_id)`, inheriting `lane`, `cwd`, `owner_session`, `notify_session_id`, `notify_on_finish`); when `sequential == true`, each step `i > 0` sets `depends_on = vec![child[i - 1].id]`.
  - Marks original `job_id` as `Cancelled` (or metadata `splitInto: [...]`) and suppresses duplicate notification on the split source since child jobs report their outcomes.

## 4. Tool & HTTP Contracts

- **LLM `job` tool**:
  - Actions: `"queue"`, `"schedule"`, `"status"`, `"list"`, `"wait"`, `"order"`, `"hold"`, `"release"`, `"merge"`, `"split"`, `"cancel"`, `"restart"`, `"notify"`.
- **HTTP Routes (`/api/job/*` + legacy `/api/experimental/lane*` aliases)**:
  - `GET /api/job` (`lane?`, `state?`, `kind?`, `include_terminal?`) -> `{ data: LaneStatus[], jobs: Job[], terminalCount? }` (terminal records cleaned automatically at boot via `delete_terminal_jobs` and pruned past the in-memory cap)
  - `POST /api/job` -> enqueue/schedule a job (`200`/`201` `{ job, subscribed }`)
  - `POST /api/job/cleanup` and `DELETE /api/job/terminal` (`{ lane? }`) -> purge terminal finished/failed/cancelled/merged jobs and return removed count
  - `POST /api/job/restart` -> `{ sessionID?, reason?, resumePrompt?, delayMs?, dependsOn? }` -> `{ job, status: "restarting" | "scheduled" | "waiting_dep" }`
  - `POST /api/job/merge` -> `{ jobIDs, command?, separator?, priority?, label? }` -> `{ job, mergedIDs }`
  - `POST /api/job/{id}/split` -> `{ commands, sequential?, priority?, reason? }` -> `{ parentID, jobs }`
  - `POST /api/job/{id}/order` -> `{ priority }` -> `204`
  - `POST /api/job/{id}/hold` -> `200` `{ job }`
  - `POST /api/job/{id}/release` -> `200` `{ job }`
  - `POST /api/job/{id}/cancel` -> `204`
  - Compat aliases preserved on `JobService`: `GET /api/experimental/lane`, `POST /api/experimental/lane/{id}/{order,cancel}`, plus `GET/POST/PATCH/DELETE /api/experimental/schedule*`.
- **SSE Events**:
  - `job.queued`, `job.scheduled`, `job.held`, `job.started`, `job.merged`, `job.split`, `job.finished`, `job.cancelled`, `job.restarting`, `job.restart_resumed` (alongside compatible `lane.*` payloads on command transitions so existing UI subscribers stay live).

## 5. Mission Runtime extensions (P0 + P1 shipped; P2 design target)

**P0 shipped (Wave B, commits `4501e7b`..`fa9d04a`):** foreground conveyor
shell jobs register with the Wait Manager (`crates/oc-runtime/src/runtime/waits.rs`) as
`{kind:"shell", targetID: job_id, canBackground:true}` and detach promptly while
the job continues; jobs enqueue with `notify_on_finish:true` +
`notify_session_id` and completion is delivered through the durable inbox
(`msg_job_{job}_{sid}`), preserving existing notification/restore semantics.
Tool/job metadata `{verification:true|object, repoRoot?, snapshotHash?, scope?,
paths?, recipeID?}` is honored by the verification ledger
(`turn/verify/shell_override.rs`), and wrapped verification commands (`flock`,
`timeout`, `env`, `nice`, `bash -lc`, `xargs`, scripts) are recognized by the
shared classifier. Everything in Sections 1–4 above stays valid: existing
`JobKind` values, `JobState` variants, tool actions, routes and SSE events are
preserved unchanged.

**P1 shipped (Wave C, commits `f79e716`, `423510c`, `9970e89`, `4821bab`):**
`JobService::watch`/`set_metadata`/`enqueue_with_metadata`, async verification
recipe jobs (`verify:<recipe>`), and mission continuation/retry Prompt jobs are
specified in §5.2. **P2 items in §5.1, §5.3 and §5.4 remain design targets —
not yet implemented** (see [34](34-mission-runtime.md) §6.2 Safe deploy, §6.1
full workspace manifest, §6.3 Session Audit).

### 5.1 `JobKind::Deploy` (P2 target)

- New variant `JobKind::Deploy` serialized as `"deploy"` (every exhaustive
  match over `JobKind` updated). The `job` tool gains an optional `deploy`
  action.
- HTTP `POST /api/job/deploy` with body
  `{serviceID, repoID?, recipeID?, artifactPath?, targetPath?, version?, dryRun?}`
  (optional fields omitted, never `null`) → `200`/`201` `{job, subscribed}`;
  `404` unknown service/repo/session; `409` invalid/unconfigured/live;
  `503` jobs unavailable. Existing `/api/job/*` routes and payloads are
  unchanged.
- Durable state: table `deploy_run(id job_ PK, service_id, repo_id,
  artifact_path, target_path, artifact_digest, previous_target_path?,
  rollback_path?, phase, error?, created, updated)` in migration
  `0021_deploy_audit`; ledger event `deploy.phase`.
- Phases: `pending -> staging -> staged -> swapping -> restarting? -> verifying
  -> succeeded`; failures in `staging`/`staged` go to `failed` (live untouched);
  failures in `swapping`/`restarting`/`verifying` go to `rolling_back ->
  rolled_back` (job failed) or `rollback_failed`.
- SSE ephemeral v1 `job.deploy.phase` `{jobID, serviceID, phase, error?}`; the
  phase is persisted synchronously before and after each transition so kill -9
  recovery can finish or roll back idempotently from `deploy_run` plus the
  backup marker.
- Engine protections: only a deploy job may write manifest live paths; ordinary
  tools/shell/jobs deny them with `live_path_protected`; staging/verify never
  touch live SQLite DB/WAL/SHM (`*.db`, `*.db-wal`, `*.db-shm`); web dist is
  staged as a sibling directory and swapped atomically; preflight disk/RAM
  budgets can refuse the job before staging.

### 5.2 Verification recipe jobs and P1 job APIs (shipped)

**Shipped P1 (Wave C, `f79e716` + `bf21f8a` payloads).**

- **`oc-jobs` service APIs** (`crates/oc-jobs/src/service/{watch.rs,metadata.rs,enqueue.rs}`):
  - `JobService::watch(id) -> Result<JobWatch, JobError>` re-exported as
    `oc_jobs::JobWatch` (`current()`, `snapshot()`, `changed() -> Option<Job>`);
    follows `Merged { target_id }` chains transparently (cycle-capped) and
    returns `None` from `changed()` when the entry disappeared with no newer
    snapshot.
  - `set_metadata(id, Value) -> Result<Job, JobError>` follows the merged
    target, updates `job.metadata`, emits `events.changed` (persisted by the
    host bridge, survives restore).
  - `enqueue_with_metadata(lane, NewJob, Value) -> Result<EnqueueResult, JobError>`
    atomically attaches metadata at initial insert (stored in `job.metadata_json`);
    no `NewJob` literal changes.
  - Tests `crates/oc-jobs/tests/watch_metadata.rs`:
    `metadata_attach_watch_and_restore`,
    `watch_follows_merged_target_and_metadata_follows_target`,
    `metadata_value_is_opaque`.
- **Async verification recipe jobs** (`turn/verify/{async_pipeline,watcher,recipe,reattach}.rs`):
  - Recipes come from `oc_config::load_workspace_recipes` (`.escape-agent/
    workspace.json` JSONC top-level `verification` + `repos[].verification`,
    `async` default true, `timeoutMs` default 1_800_000; full manifest fields
    remain P2 target).
  - `Runtime::enqueue_verification_recipe` ensures the active mission, claims
    `mission_delivery` key `verify:{missionID}:{repoRoot}:{snapshotHash}:{recipeID}`
    (`direction "out"`, ref `ver_...`; duplicate → `Ok(None)`), and enqueues or
    coalesces a `JobKind::Command` with label `verify:<recipe>` (via
    `set_metadata`-compatible `enqueue_with_metadata`), reason `verification
    recipe <id>`, owner/notify session, `notify_on_finish: false`,
    `tree_rev = Some(snapshotHash)` and metadata
    `{"verification":{repoRoot,snapshotHash,scope,paths?,recipeID,id,timeoutMs,command,managed:true}}`.
    Recipe `cwd` and `env` apply (`env 'K=V' ... <command>` prefix); lane is the
    classifier lane or `default`. Emits durable `verification.queued` and spawns
    the watcher. `auto_enqueue_verification` queues every configured `async:true`
    recipe idempotently.
  - Watcher lifecycle maps job states to ledger events: `verification.queued` on
    enqueue, `verification.started` once when the job starts/runs, and terminal
    `verification.recorded` with the same `ver_` id: job `succeeded` → `passed`;
    `failed` → `failed` (message containing timeout → `timeout`; `interrupted by
    a restart` → `cancelled` with signature `restart:verification_interrupted`);
    `cancelled`/`merged` → `cancelled`; recipe timeout (`timeoutMs`, enforced by
    the watcher at the deadline by cancelling the running job) → `timeout`.
    Recorded fields: `exitCode`, `durationMs`, `failureSignature`
    `{status}:exit={exit|none}:cmd={short command}`, `source: "recipe"`, captured
    repo/snapshot/scope/paths/recipeID/jobID and original recipe command.
  - A stale snapshot records evidence for its captured snapshot only and never
    clears newer edits. Pending/running verification suppresses the
    `verify_on_stop` nudge; configured async recipes auto-enqueue and suppress
    the nudge; sync recipes (`async: false`) do not auto-enqueue and keep the
    nudge-cap path; failed same-snapshot evidence keeps its delivery claim.
    Foreground tool/job recording skips metadata marked `managed: true`.
  - Restart (`f79e716` + C1b `423510c`): `recover/boot.rs` runs
    `reconcile_verification_records` (interrupted `running` rows terminalize
    with the same `ver_` id and `restart:verification_interrupted` signature;
    queued rows untouched) then `reattach_verification_watchers` (scans
    queued/running rows, skips missing job/`job_id: None`/terminal rows,
    rebuilds watch spec from row + job metadata fallbacks, sets
    `started_emitted = row.status == "running"`, dedupes via watcher registry).
  - Tests: `oc-config/tests/workspace_recipes.rs`,
    `tests/runtime/verify_async_{pipeline,snapshot,recipes,restart}.rs`
    (`enqueue_emits_queued_started_recorded_and_maps_success`,
    `duplicate_enqueue_is_idempotent_and_per_recipe_keys_coalesce`,
    `failed_and_cancelled_jobs_map_to_terminal_statuses`,
    `recipe_timeout_cancels_job_and_records_timeout`,
    `stale_snapshot_records_its_own_evidence_only`,
    `auto_enqueues_recipe_and_suppresses_nudge`,
    `pending_verification_suppresses_nudge_on_next_turn`,
    `per_repo_recipe_routing_enqueues_each_repo_recipe`,
    `sync_recipe_does_not_auto_enqueue_and_nudge_cap_applies`,
    `restart_reattaches_queued_verification_and_records_once`).
- **Mission continuation and retry Prompt jobs** (all `JobKind::Prompt`,
  idempotent via `mission_delivery` + deterministic `msg_{job}_{run}`):
  - Boot recovery (`recover/mission.rs`): label `runtime:mission_resume`, key
    `resume:{mission_id}:{anchor}` (anchor = latest non-`recovery` checkpoint or
    `"none"`), claimed before enqueue; reason `Mission recovery resume ({key})`,
    priority 100, delay 1500 ms, owner/notify root; prefix cap
    `count_delivery_prefix("resume:{mission_id}:") >= 3` blocks with status
    `Blocked`; writes checkpoint trigger `recovery` after enqueue.
  - Step-limit continuation (`turn/settle.rs`): label `runtime:mission_resume`,
    reason `Mission step-limit continuation ({key})`, key
    `continue:{mission_id}:{checkpoint_id}` (direction `"out"`, ref checkpoint),
    prefix cap `MAX_MISSION_STEP_LIMIT_CONTINUES = 3`, delay 1500 ms,
    owner/notify session; checkpoint trigger `step_limit` anchors the state.
  - Durable provider retry (`runtime/reliability/retry.rs`): label
    `runtime:auto_retry`, `enqueue_with_metadata` metadata
    `{"retry":{attempt,maxAttempts,scheduledAt,atMs,delayMs,sessionID,assistantMessageID,message,error,idempotencyKey,model?,missionID?}}`,
    key `retry:{session_id}:{attempt}:{assistant_message_id}` claimed before
    enqueue, backoff `[10s,25s,60s,120s]` max 4 attempts, explicit
    `Retry-After` honored (2s..180s), no model fallback. Runtime sync-persists
    Scheduled/Cancelled job snapshots via `Store::save_job`; boot
    `restore_pending_retries` rehydrates pending state from metadata (legacy
    reason fallback), skips/cancels consumed jobs, keeps the highest attempt
    and cleans terminal/missing entries. Tests `tests/runtime/reliability/
    durable_retry*.rs`.

### 5.3 Job lock wait audit (P2 target)

- `job` queue timestamps (`queued_ms`, `started_ms`) feed the P2 Session Audit
  report: `jobs.lockWaitMs {total,max,p95}`, `jobs.longestWait
  {jobID,lane,waitedMs}`, and the `job_lock_wait` warning when a wait exceeds
  60 s (configurable). Additive index `job_audit_lane_queued` in
  `0021_deploy_audit`; no behavior change to scheduling or notifications.

### 5.4 Manifest budgets and protected paths (P2 target)

- The `.escape-agent/workspace.json` manifest (`docs/34` §6.1) supplies
  `budgets.{diskMinFreeGb?,ramMinFreeMb?,maxParallelHeavyJobs?,
  maxParallelCargoTargets?,targetDir?}` for job preflight/concurrency checks and
  `protectedPaths`/`livePaths` globs that feed the PDP (`live_path_protected`)
  and deploy. Absent manifest → current defaults.
- Existing `job.*`/`lane.*` SSE events, notification delivery (deterministic
  `msg_job_{job}_{sid}` ids), restore semantics and self-restart behavior are
  unchanged.
