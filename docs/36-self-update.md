# 36 — Self-Update, Auto-Update & Verbatim Exact Resume

This document specifies the design for automatic self-updates pulled from the
public GitHub repository (`escape-system/escape-agent`), safe atomic binary +
UI + schema-guarded swaps with auto-rollback, and **verbatim exact resume** of
every active session, coordinator, worker, retry, permission prompt, goal,
mission, job, and automation across an update restart.

It complements [23-release.md](23-release.md) (CI release artifacts),
[33-jobs.md](33-jobs.md) (self-restart & conveyor),
[34-mission-runtime.md](34-mission-runtime.md) (Safe deploy, checkpoints &
recovery), and [35-windows-compatibility.md](35-windows-compatibility.md)
(Windows paths & `.exe` handling).

---

## 1. Goals & Non-Goals

### Goals
1. **Public GitHub Releases source:** Pull official release archives directly
   from `https://api.github.com/repos/escape-system/escape-agent/releases/latest`
   without requiring authentication (using `ETag` / `If-None-Match` conditional
   polling; optional `ESCAPE_GITHUB_TOKEN` env var only for shared-IP rate
   limits, never stored in config or logs).
2. **Automatic end-to-end updates:** Detect new releases, download and verify
   `SHA256SUMS` + binary version + UI assets in the background, swap atomically,
   restart on the **exact same port**, pass a health gate, and quarantine any
   broken release automatically on rollback.
3. **Verbatim exact resume:** After an update restart, every previously active
   root, `organizer`/`foreman` peer, worker subagent, pending `auto_retry`
   timer, pending human `permission.asked` prompt, active goal/mission, queued
   conveyor job, and in-flight shell automation picks up from the **exact point
   where it stopped** — zero lost state, zero false `"failed"` deliveries, zero
   expired temporary context boxes, zero lost permissions.
4. **Fix prerequisite restart/resume traps first:** Eliminate the existing
   restart and recovery defects surfaced in our workspace audit before turning
   on unattended auto-updates.

### Non-Goals
- Pulling from arbitrary third-party URLs or unsigned builds.
- Updating `linux-aarch64` or `macos-*` until `.github/workflows/release.yml`
  publishes those targets (unsupported hosts report `"unsupported_platform"`
  honestly instead of faking success).
- Modifying or replacing live user data in `<data_dir>` except creating a
  pre-migration SQLite backup for rollback safety.

---

## 2. Release Source & Security Verification

- **Pinned repository & origin allowlist:**
  - Metadata API: `https://api.github.com/repos/escape-system/escape-agent/releases/latest`
    (or `/releases?per_page=10` when `updates.channel = "prerelease"`).
  - Asset downloads: HTTPS only; URL host must match `github.com` (path prefix
    `/escape-system/escape-agent/releases/download/`) and GitHub's asset redirect
    CDN (`objects.githubusercontent.com` / `release-assets.githubusercontent.com`).
    Any other host, HTTP downgrade, or redirect outside the allowlist is rejected.
- **Rate-limit hygiene:** Store `etag` and `last_checked_ms` durably; send
  `If-None-Match` on every poll so unchanged releases return `304 Not Modified`
  and cost zero unauthenticated rate quota.
- **Platform archive mapping** (matching [release.yml](../.github/workflows/release.yml)):
  - `linux` + `x86_64` → `escape-agent-<ver>-linux-x86_64.tar.gz`
  - `windows` + `x86_64` → `escape-agent-<ver>-windows-x86_64.zip`
  - Sidecar: `SHA256SUMS` (required; refuse to install if missing or mismatched).
- **Download resilience:** Reuse shared streaming download / `sha256_hex` /
  archive extraction helpers (aligned with `escape-antigravity/src/acp/install/`),
  using **idle-progress timeout** (reset on every received byte chunk) plus
  HTTP `Range` resume instead of a blind total wall-clock cap.
- **Quarantine check:** Never auto-install a version present in
  `quarantinedVersions` (recorded automatically if a release crashed or failed
  the health gate and rolled back). Manual `apply --force` can override.
- **Pre-swap validation (on same filesystem as target):**
  1. Verify archive SHA-256 against `SHA256SUMS`.
  2. Extract with strict path-traversal rejection (no `..`, no absolute paths,
     no symlinks escaping the staging root).
  3. Execute `<staged_bin> --version` (with `.kill_on_drop(true)` and bounded
     timeout) and assert exact stdout `escape-agent <target_version>`.
  4. Assert `<staged_web_dist>/index.html` exists and is readable.
  5. Check available disk space (staging + backup + optional DB backup).

---

## 3. Prerequisite Fixes (Must Land Before Auto-Update)

| Area | File(s) | Required Fix |
|---|---|---|
| Exact-port handoff | `crates/escape-cli/src/net.rs` | Currently retries `AddrInUse` for only `20 × 50ms = 1s`, then silently hops to `port + 1`. Add exact-port mode during planned restarts/updates (waiting generously up to `15s`+ / old PID exit) so clients, bookmarks, bridges, and SSE reconnects stay on the exact same port. |
| Restart response flush | `crates/escape-cli/src/job/restart.rs` | Replace blind `180ms` sleep before `shutdown.cancel()` with a real response-flush barrier / grace so callers receive the restart acknowledgement cleanly. |
| Service registration safety | `crates/escape-cli/src/service.rs` | Retry transient `service.json` read errors/atomic-replace races instead of immediately killing a healthy running server. |
| Deploy health backoff | `crates/escape-runtime/src/job/deploy/health.rs` | Replace linear `50..200ms` (500ms total across 5 tries) with real exponential backoff (`250ms, 500ms, 1s, 2s, 4s`, capped at `5s`, default total readiness budget `>= 30s`). |
| Mission recovery cap & atomicity | `crates/escape-runtime/src/recover/mission.rs` | Call `claim_delivery` **after** `jobs.enqueue` succeeds (never burn a checkpoint on transient enqueue failure); replace lifetime `MAX_MISSION_RECOVERY_RESUMES = 3` with a progress-reset / time-windowed crash-loop guard; exempt planned `update` restarts completely; do not let an unrelated inbox note skip mission recovery via `woken.contains(root)`. |
| Child restart classification | `crates/escape-runtime/src/recover/child.rs` | Report planned `shutdown` / `update` interruptions to parent/coordinator as `"interrupted"` (not `"failed"`). |
| Goal recovery & reopen | `crates/escape-runtime/src/runtime/reliability/goal.rs` | Exempt planned `update` restarts from `MAX_BOOT_RECOVERY_RESUMES = 3`; emit `publish_goal_updated` on status transitions; remove the 19-word English/Turkish keyword gate on follow-up reopen. |
| Shell automation recovery | `crates/escape-runtime/src/automation/shell.rs` | Persist active `job_id` / `launch_run_count` and reattach `wait_terminal_job` at boot so one-shot `at` shell automations never strand permanently after a restart. |
| Temp context-box preservation | `crates/escape-runtime/src/turn/compaction/keep.rs` | Never expire temporary boxes owned by active, sleeping, retrying, or peer sessions (and never expire boxes on update shutdown). |
| Terminal job retention | `crates/escape-store/src/job.rs`, `crates/escape-cli/src/bootstrap/runtime.rs` | Replace unconditional boot-time `delete_terminal_jobs(None)` with a retention window (e.g., preserve recent terminal jobs / update records for forensics and Session Audit). |
| Child progress heartbeats | `crates/escape-runtime/src/turn/acp/events/`, `turn/compaction/`, `subagent/wait/child.rs` | Ensure ACP & compaction heartbeats and `waiting_permission` idle-freeze land alongside so resumed workers don't immediately hit false `3600s` inactivity kills. |
| `job_deploy` manifest safety | `crates/escape-server/src/data/job_deploy.rs` | Do not silently fall back from an invalid `session_dir` manifest to `state.directory()`. |

---

## 4. Configuration Schema (`updates.*`)

Hot-reloadable via `ConfigService` (`~/.config/escape-agent/escape.jsonc`):

```jsonc
{
  "updates": {
    "enabled": true,
    "auto_update": true,
    "channel": "stable",            // "stable" | "prerelease"
    "check_interval_seconds": 1800, // min 300
    "apply_policy": "idle_or_checkpoint", // "idle_only" | "idle_or_checkpoint" | "notify_only"
    "drain_grace_seconds": 30,      // wait for short active steps before snapshotting
    "health_timeout_seconds": 60,   // watchdog deadline before automatic rollback
    "keep_backups": 2               // number of timestamped backups retained
  }
}
```

- `idle_only`: Stage in background, apply only when zero sessions/jobs/deploys are active.
- `idle_or_checkpoint` (default): Stage in background; if idle, apply immediately; if active, wait up to `drain_grace_seconds` (always waiting unconditionally for active `deploy` / DB-migration / other `update` swaps to complete), then capture the verbatim resume snapshot, swap, restart, health-gate, and resume automatically.
- `notify_only`: Check (and optionally stage) and emit `update.available`, waiting for explicit `POST /api/update/apply` or `escape-agent update apply`.

---

## 5. Update State Machine & Atomic Swap

Durable state is stored in `<data_dir>/update-state.json` (written via temp file
+ `fsync` + atomic rename) so the standalone watchdog and rollback path work
even before SQLite opens or if a new release fails during schema migration.

Phases:
```
idle -> checking -> available -> downloading -> verifying -> staged
     -> draining -> snapshotting -> swapping -> restarting
     -> health_checking -> resuming -> succeeded
```
Failure / recovery path:
```
health_checking | restarting | migration_error
  -> rolling_back -> rolled_back (quarantines target version, restores backup + DB if schema bumped, resumes!)
```

### Target Path Resolution
- **Binary:** `std::env::current_exe()` (resolving symlinks safely to update the actual target file, preserving permissions `0755` on Unix).
- **Web UI (`web/dist`):** Exact active directory used by `serve`:
  1. Explicit `--web-dist` / `ESCAPE_WEB_DIST` (if set), else
  2. Exe-relative `<exe_dir>/web/dist` (matching `paths::discover_web_dist`).
- **Database safety:** Never overwrite `<data_dir>/escape.db{,-wal,-shm,.lock}` during normal swap. Before starting the new binary, capture a consistent online backup (`VACUUM INTO '<data_dir>/backups/escape.db.pre-<from>-to-<to>-<ts>'`) and record the source SQLite `PRAGMA user_version`. On rollback, restore the DB backup **only if** `user_version` changed (or DB failed to open cleanly) under the failed release.

### Platform Swap Rules
- **Linux (unmanaged):** Atomic same-FS rename `bin.bak-<ts>` + `bin.new -> bin`, same-FS dir swap `web/dist.bak-<ts>` + `web/dist.new -> web/dist`, spawn detached `update-watchdog`, then `exec()` the new binary with exact original `args_os()`.
- **Linux (`systemd` — `INVOCATION_ID` / `NOTIFY_SOCKET`):** Same atomic swap, spawn detached `update-watchdog` outside cgroup (`systemd-run` when available or clean supervisor exit), exit `0` so `Restart=always` launches the new inode immediately.
- **Windows:** Running `.exe` cannot be overwritten directly: rename `escape-agent.exe` → `escape-agent.exe.old-<ts>`, rename `escape-agent.exe.new` → `escape-agent.exe`, swap `web/dist`, spawn detached watchdog + new server (`DETACHED_PROCESS`), and delete `.old-*` files on the next healthy boot.

---

## 6. Verbatim Exact Resume Protocol

Planned updates must never feel like a crash. Every piece of live execution
state is flushed, snapshotted, preserved across restart, and replayed verbatim:

1. **Admission pause (not data loss):** Right before snapshotting, mark runtime
   `update_draining = true`. New HTTP prompt admissions still persist durably
   into SQLite `session_inbox` (returning accepted), but actor wakeup is held
   until the new binary enters `resuming`.
2. **Graceful step drain:** Wait up to `drain_grace_seconds` for in-flight
   short tool calls/LLM steps to hit a clean boundary. Flush all open assistant
   messages, reasoning deltas, partial tool outputs, and `session.instructions`
   to SQLite. Wait unconditionally for any active `deploy` or SQLite write tx.
3. **Snapshot contents (persisted atomically to `<data_dir>/update-resume-<id>.json` + SQLite `mission_checkpoint`):**
   - **Active sessions** (roots, `organizer`/`foreman` peers, worker subagents):
     `sessionID`, `parentID`, `peerID`, `coordinatorID`, `rootID`, `agent`,
     exact `model` (`provider/id#variant`), active `credentialID`, `flags`,
     `acpSessionID` + `acpPolicySignature`, `step` / `stepCap`,
     `lastAssistantMessageID`, open tool call IDs & state, whether waiting on
     children or jobs, and exact `role` (`primary` | `coordinator` | `subagent`).
   - **Pending `PermissionBroker` prompts** (currently in-memory only):
     exact `{ id, sessionID, tool, resources, metadata, createdAt }` list.
     Shutting down for an update must **not** send `Deny("server shutting down")`
     to those sessions; after boot, the broker re-registers and re-publishes
     every pending `permission.asked` verbatim so the user answers normally.
   - **Pending `auto_retry` timers:** Exact `sessionID`, `attempt`, `nextDueAt`,
     `reason`, `model`, `deliveryKey`. Restored without burning an attempt or
     resetting backoff.
   - **Active `goals`, `missions`, and `plan_nodes`:** Exact IDs, epochs,
     criteria, and detached `WaitHandle` IDs.
   - **Conveyor `escape-jobs`:**
     - `Queued`, `WaitingDep`, `Scheduled`: preserved untouched in SQLite.
     - `Running` command jobs that did not finish inside `drain_grace_seconds`:
       classified honestly as `interrupted_by_update` (never silent failure!).
       Jobs marked explicitly idempotent (e.g., read-only checks, `verify:*`
       recipes, builds) are re-queued automatically with preserved
       `subscribers` / `dependsOn`; potentially side-effecting arbitrary shell
       commands are surfaced verbatim in the owning session's `<update-resume>`
       block so the agent inspects state before re-running instead of blindly
       duplicating destructive side effects.
   - **In-flight shell automations:** `{ automationID, jobID, runCount, launchMs }`
     reattached via `wait_terminal_job` (or notified cleanly).
   - **Context boxes:** Never expired during update shutdown.
4. **Post-restart replay (`resuming` phase, only AFTER health gate passes):**
   - Rebind the **exact original port**.
   - Restore pending `PermissionBroker` asks & publish `permission.asked`.
   - Restore `auto_retry` jobs with original `nextDueAt` (or immediate if due
     during downtime).
   - Re-queue idempotent interrupted jobs & reattach shell automations.
   - Re-enqueue verbatim resume inbox messages (`id = msg_update_resume_<upd_id>_<sid>`,
     idempotent across double-boot!) for every active root/coordinator/worker
     whose turn was in flight:
     ```xml
     <update-resume id="upd_..." from="0.9.8" to="0.9.9" downtime_ms="1840">
     Server updated cleanly from v0.9.8 to v0.9.9 and resumed exact prior state.
     Continue immediately from where you left off without redoing completed work.
     <!-- exact pending tool calls, interrupted non-idempotent jobs, active children/waits, pending permissions -->
     </update-resume>
     ```
   - Mark `idle_reason = "update"` (never `"failed"`) so parent watchers do not
     emit spurious failure envelopes, and **do not** increment crash-loop
     recovery counters (`MAX_MISSION_RECOVERY_RESUMES` / `MAX_BOOT_RECOVERY_RESUMES`).
   - Emit SSE `update.completed` with `{ id, fromVersion, toVersion, downtimeMs,
     resumedSessions, restoredPermissions, requeuedJobs, webDistUpdated }`.
   - Clear `update_draining` so buffered inbox admissions drain in exact FIFO order.

---

## 7. Health Gate, Watchdog & Automatic Rollback

A detached watchdog helper (`escape-agent update-watchdog --state <path>`) runs
across the restart boundary:
1. Waits for the old PID to exit (if `systemd` / Windows detach).
2. Monitors the new server PID up to `health_timeout_seconds` (default `60s`):
   - If the new PID exits non-zero (e.g. `SIGILL`, panic, bad migration) **or**
     does not transition `update-state.json` to `health_checking -> resuming`
     before the deadline:
     1. Atomically swap `binBackupPath -> binPath` and
        `webDistBackupPath -> webDistPath`.
     2. If `current_user_version != preUpdateUserVersion` (or DB fails sanity
        open), restore `dbBackupPath` atomically.
     3. Append `toVersion` to `quarantinedVersions` with failure reason +
        timestamp (prevents infinite update-rollback loops).
     4. Restart the restored old binary on the exact same port.
     5. Old binary sees `phase == "rolling_back"` on boot, delivers
        `<update-rolled-back to="vA.B.C" restored="vX.Y.Z" reason="...">` +
        runs the exact same resume snapshot so work still continues verbatim!
3. The new binary itself runs self-health checks before marking `resuming`:
   - SQLite DB opens and integrity check on schema version passes.
   - HTTP listener is bound on the exact target port.
   - Local `GET /` returns `200` and authenticated `GET /api/info` returns
     `version == toVersion` and `pid == current_pid`.
4. After healthy boot, delete `.old-*` Windows binaries and prune backups past
   `keep_backups` (default `2`).

---

## 8. HTTP, SSE, CLI & UI Surface

### HTTP API (`escape-server`, auth-protected)
- `GET /api/update/status` — current version, latest known release, phase,
  progress bytes/total, active snapshot summary, backups, `quarantinedVersions`.
- `POST /api/update/check` — force conditional GitHub check (`ETag`).
- `POST /api/update/apply` — body `{ version?, force?, drainGraceSeconds? }`;
  stages & executes update transaction (returns `202` with `updateID`).
- `POST /api/update/rollback` — restore most recent (or named) backup safely.
- `POST /api/update/unquarantine` — remove a version from `quarantinedVersions`.

### SSE Events
- `update.available` (`{ currentVersion, targetVersion, releaseUrl, notes? }`)
- `update.phase` (`{ id, phase, targetVersion, downloadedBytes?, totalBytes? }`)
- `update.completed` (`{ id, fromVersion, toVersion, downtimeMs, resumedSessions, restoredPermissions, requeuedJobs, webDistUpdated }`)
- `update.rolled_back` (`{ id, attemptedVersion, restoredVersion, reason }`)
- `update.failed` (`{ id, targetVersion, phase, error }`)

### CLI Subcommands (`escape-cli`)
- `escape-agent update status`
- `escape-agent update check`
- `escape-agent update apply [--version vX.Y.Z] [--force] [--drain-grace-seconds N]`
- `escape-agent update rollback [--backup <ts>]`
- `escape-agent update-watchdog --state <path>` *(internal detached helper)*

### UI (`ui/app`)
- Settings panel under `Updates`: toggle `enabled`, `auto_update`, `channel`,
  `apply_policy`, `check_interval_seconds`, manual "Check now" / "Update now" /
  "Rollback" buttons, backup & quarantine list.
- Live non-intrusive status banner during `downloading` → `restarting` →
  `resuming`.
- On `update.completed` with `webDistUpdated: true`: prompt or softly reload
  once idle so browser tabs never hit stale hashed JS/CSS chunk 404s.

---

## 9. Acceptance & Offline Test Matrix

Per `AGENTS.md`, all tests are offline and deterministic:
1. **GitHub client & verification:** Fake local HTTP server covering `200`, `304 ETag`, redirect allowlist rejection, wrong host rejection, bad `SHA256SUMS`, path-traversal archive entry, `--version` mismatch, prerelease filtering, quarantined-version skip, chunked idle timeout + `Range` resume.
2. **Swap & rollback:** Temp dir with fake old/new binaries + fake `web/dist` (both exe-relative and `--web-dist` override), verifying DB/WAL/SHM untouched, backup retention, Windows `.exe.old` plan/cleanup, and watchdog rollback when new binary exits `1` or hangs past `health_timeout_seconds` (plus DB restore when `user_version` bumps).
3. **Verbatim exact resume (end-to-end restart test):** Active root + `organizer` + worker subagent + pending `PermissionAsk` + pending `auto_retry` timer + active `goal` + `mission` + queued job + idempotent `verify:*` job + non-idempotent running shell job + one-shot `at` shell automation + tree temporary `context_box` → trigger update restart → verify exact same port, zero false `"failed"`, permission still pending and answerable, retry timer preserved, temp box intact, idempotent job re-queued, non-idempotent job surfaced in `<update-resume>`, shell automation reattached, and crash-loop counters unchanged.
4. **No-loop guarantee:** Rolled-back version is quarantined and skipped by subsequent auto-update checks until `unquarantine` or a newer version is published.
