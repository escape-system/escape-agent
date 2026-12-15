# 33 — Job Conveyor, Scheduler, Foreman Coordinator & Self-Restart (`oc-jobs`)

Status: Draft -> Active design spec for v0.5 (`oc-lanes` + `builder` replacement).

## 1. Goals

Replace the legacy single-purpose `oc-lanes` ticket queue and passive `builder` runner with a unified, durable **job conveyor belt** (`oc-jobs`):

1. **Conveyor & Timer Scheduler**:
   - Unified SQLite persistence (`job` table, `job_<n>` IDs) combining resource-serialized shell commands (`cargo:*`, `node:*`, `gpu`, `network`, `restart`, `default`), delayed/interval/cron timers, dependency chains (`depends_on`), and self-restart checkpoints.
   - Automatic `tree_rev` coalescing for active build/test runs so identical `(lane, command, cwd, tree_rev)` submissions reuse one live job without cancelling shared work on subscriber timeout.
2. **Conveyor Supervisor Operations (`merge`, `split`, `hold`, `release`, `order`)**:
   - Queued or `held` jobs can be inspected, held, reprioritized, merged into a single consolidated compound command (forwarding all subscribers and completion waiters), or split into parallel or sequential `depends_on` jobs.
3. **LLM Notifications**:
   - Async jobs (`notify: true` default on queued/scheduled/released jobs, timed-out waits, and background shell jobs) automatically notify every subscribed/waiting `notify_session_id` upon reaching terminal status (`succeeded`, `failed`, `cancelled`, or compound completion via `merged -> target_id`) by enqueuing a durable inbox message and waking `Runtime::notify`.
   - Foreground callers that await completion inline suppress duplicate wakeup spam.
4. **LLM Conveyor Manager (`foreman`, replacing `builder` and `steward`)**:
   - Built-in subagent `foreman` (`mode: "subagent"`, default `role: "coordinator"`, `steps: 120`).
   - Like `organizer` (which manages worker subagents and keys), `foreman` manages the `job` conveyor belt: inspects queue depth, holds, merges duplicate/batchable verification jobs, splits monolithic or failing pipelines, schedules follow-up timers/crons, runs CI gates cleanly, and coordinates safe bot self-restarts.
   - Read-only on source files (`edit`/`write`/`patch` denied); allowed `job`, `shell`, `read`, `glob`, `grep`, `code_map`, `subagent`, `roster`, `talk`, `session_write`, `digest`, `key_health`, `box:read`, `box:write`, `external_directory`.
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
